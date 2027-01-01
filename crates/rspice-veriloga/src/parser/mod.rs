//! Verilog-A/AMS Parser
//!
//! Recursive descent parser for Verilog-A LRM 2.4 syntax.
//! Produces AST from token stream.

use crate::ast::*;
use crate::error::{ParseError, ParseErrorKind};
use crate::lexer::{Token, TokenKind};
use crate::numeric_literal::parse_numeric_literal;
use crate::source::Span;
use smol_str::SmolStr;

mod aggregates;
mod assertions;
mod bind;
mod bits;
mod clocking;
mod config;
mod digital;
mod digital_routines;
mod enums;
mod foreach;
mod gate_arrays;
mod generate;
mod hierarchical_names;
mod implicit_nets;
mod interfaces;
mod membership;
mod packages;
mod paramset;
mod port_mappings;
mod records;
mod scope_rules;
mod specify;
mod time_declarations;
mod type_parameters;
mod typedefs;
mod udp;

pub(crate) use config::WORK_LIBRARY;
pub(crate) use generate::packed::{
    MemberOrigin, Shape as PackedShape, has_pattern as assignment_pattern, patterns_need_types,
    size_packed_override,
};
pub(crate) use generate::{
    bind_package_routine, bind_routine_calls, flatten_typed_objects, rewrite_aggregate_accesses,
    rewrite_record_accesses, rewrite_record_routine,
};
pub(crate) use paramset::PARAMSET_OVERLOAD_MARK;

/// Direction, object kind and packed shape inherited by bare port names.
struct PortContext {
    direction: PortDirection,
    discipline: Option<SmolStr>,
    signedness: Signedness,
    range: Option<VectorRange>,
    inner: Vec<VectorRange>,
    net_type: Option<PortNetType>,
    nettype: Option<TypeRef>,
}

/// Parser for Verilog-A/AMS
pub struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    /// The mistakes read past so far, each where the reading resumed after
    /// it (see [`Self::recover`]).
    recovered: Vec<ParseError>,
    /// Processes declared so far in the module being parsed, used to hand out
    /// [`DigitalProcessId`]s in declaration order.
    next_process_id: u32,
    time_scale: crate::time_scale::ModuleTimeScale,
    /// An active directive overrides compilation-unit defaults in design
    /// elements only, never the compilation unit's own expressions.
    directive_time_scale: Option<crate::time_scale::ModuleTimeScale>,
    net_defaults: Vec<(u32, Option<DigitalNetKind>)>,
    hierarchical_names: std::collections::BTreeMap<SmolStr, HierarchicalName>,
    pattern_targets: PackedTargets,
    pattern_cast: bool,
    named_cast: bool,
    reserved_names: std::collections::HashSet<SmolStr>,
    next_reference_id: usize,
    reference_symbols: std::collections::HashMap<Span, SmolStr>,
    interface_names: std::cell::OnceCell<std::collections::HashSet<SmolStr>>,
    authored_identifiers: std::sync::Arc<std::collections::HashSet<SmolStr>>,
    escaped_cell_names: std::collections::BTreeSet<SmolStr>,
    /// The library the source being read goes into, after a library marker.
    library: Option<SmolStr>,
    /// The library map's declaration order, after its marker.
    library_order: Option<Vec<SmolStr>>,
    /// See [`SourceFile::ignored_directives`].
    ignored_directives: Vec<(SmolStr, Span)>,
    binds: Vec<BindDirective>,
    default_clocking: Option<clocking::DefaultClocking>,
    clockvars: std::collections::HashMap<(SmolStr, SmolStr), clocking::Clockvar>,
    /// The `` `unconnected_drive `` in force; see [`Module::unconnected_drive`].
    unconnected_drive: Option<bool>,
    /// Which value of a `min : typ : max` expression to keep.
    delay_select: crate::canonical_ir::digital::DigitalDelaySelect,
    /// The language of the text at the cursor, which the lexer's
    /// [`TokenKind::KeywordSet`] tokens set between design elements.
    language: SourceLanguage,
    /// Whether a module's generate regions and instance arrays are unrolled
    /// as it is read; see [`Self::reading_syntax_only`].
    elaborates: bool,
    /// The dynamic-array arguments of the routine whose body is being read,
    /// whose `name.size()` is the array query `$size(name)` (IEEE 1800-2017
    /// sections 7.5.2 and 20.7) and not a call of a routine `size` below a
    /// scope called `name`. Read from the argument list, so a name that was
    /// not declared an array keeps the hierarchical reading.
    dynamic_arrays: Vec<SmolStr>,
    /// Nested procedural blocks inherit their enclosing routine's lifetime.
    automatic_routine: bool,
    parameter_scopes: digital_routines::ParameterScopes,
    named_arguments: NamedArguments,
    last_routine_default: Option<u32>,
    icarus_extensions: bool,
    icarus_real_wire: bool,
}

/// Exact declaration provenance avoids interpreting an escaped module
/// parameter containing dots as a named-block or task parameter.
pub(crate) fn scoped_parameter(module: &Module, qualified: &str) -> bool {
    module.scoped_parameters.contains(qualified)
}

impl<'a> Parser<'a> {
    /// Create a new parser
    pub fn new(tokens: &'a [Token]) -> Self {
        let authored_identifiers = std::sync::Arc::new(
            tokens
                .iter()
                .filter(|token| {
                    matches!(
                        token.kind,
                        TokenKind::Identifier
                            | TokenKind::EscapedIdentifier
                            | TokenKind::SystemIdentifier
                    )
                })
                .filter_map(|token| token.text.as_deref().map(SmolStr::from))
                .collect(),
        );
        Self {
            tokens,
            pos: 0,
            recovered: Vec::new(),
            next_process_id: 0,
            time_scale: crate::time_scale::ModuleTimeScale::default(),
            directive_time_scale: None,
            net_defaults: Vec::new(),
            hierarchical_names: Default::default(),
            pattern_targets: Default::default(),
            pattern_cast: false,
            named_cast: false,
            reserved_names: Default::default(),
            authored_identifiers,
            escaped_cell_names: Default::default(),
            reference_symbols: Default::default(),
            interface_names: Default::default(),
            next_reference_id: 0,
            library: None,
            library_order: None,
            ignored_directives: Vec::new(),
            binds: Vec::new(),
            default_clocking: None,
            clockvars: Default::default(),
            unconnected_drive: None,
            delay_select: Default::default(),
            language: SourceLanguage::VerilogAms,
            elaborates: true,
            dynamic_arrays: Vec::new(),
            automatic_routine: false,
            parameter_scopes: Default::default(),
            named_arguments: Default::default(),
            last_routine_default: None,
            icarus_extensions: false,
            icarus_real_wire: false,
        }
    }

    /// Read the source as it is written: a generate region stays in
    /// [`Module::generates`] and an array of instances stays one instance,
    /// so no constant expression is evaluated and no constant function runs.
    /// A reader that wants names and places, not the elaborated design (an
    /// editor's outline, its symbols), reads this way and cannot be held by a
    /// constant function that does not end.
    pub fn reading_syntax_only(mut self) -> Self {
        self.elaborates = false;
        self
    }

    pub(crate) fn allowing_icarus_extensions(mut self, enabled: bool) -> Self {
        self.icarus_extensions = enabled;
        self
    }

    pub(crate) fn allowing_icarus_real_wire(mut self, enabled: bool) -> Self {
        self.icarus_real_wire = enabled;
        self
    }

    pub(crate) fn with_default_time_scale(
        mut self,
        scale: Option<crate::time_scale::ModuleTimeScale>,
    ) -> Self {
        if let Some(scale) = scale {
            self.time_scale = scale;
        }
        self
    }

    /// Keep `select`'s value of each `min : typ : max` expression (IEEE
    /// 1364-2005 section 5.3) instead of the typical one.
    pub(crate) fn selecting_delays(
        mut self,
        select: crate::canonical_ir::digital::DigitalDelaySelect,
    ) -> Self {
        self.delay_select = select;
        self
    }

    /// An expression, or a `min : typ : max` expression (IEEE 1364-2005
    /// section 5.3) of which the selection keeps one value. The others are
    /// parsed and dropped.
    pub(crate) fn parse_mintypmax_expression(&mut self) -> Result<Expression, ParseError> {
        use crate::canonical_ir::digital::DigitalDelaySelect;
        let min = self.parse_expression()?;
        if !self.match_token(TokenKind::Colon) {
            return Ok(min);
        }
        let typ = self.parse_expression()?;
        self.expect(TokenKind::Colon)?;
        let max = self.parse_expression()?;
        Ok(match self.delay_select {
            DigitalDelaySelect::Min => min,
            DigitalDelaySelect::Typ => typ,
            DigitalDelaySelect::Max => max,
        })
    }

    /// Parse a complete source file, refusing it at its first mistake.
    pub fn parse(&mut self) -> Result<SourceFile, ParseError> {
        self.parse_all().map_err(|mut errors| errors.swap_remove(0))
    }

    /// Parse a complete source file and find every mistake in it: after a
    /// mistake in a statement or a module item, the reading resumes past the
    /// statement or item, as [`Self::recover`] finds its end. The mistakes are
    /// in source order.
    pub fn parse_all(&mut self) -> Result<SourceFile, Vec<ParseError>> {
        let parsed = self.parse_items();
        let mut errors = std::mem::take(&mut self.recovered);
        match parsed {
            Ok(file) if errors.is_empty() => return Ok(file),
            Ok(_) => {}
            // A construct left unclosed after a mistake inside it lost its
            // closer to the mistake's recovery, as `endmodul` takes the
            // module's end with it: the mistake is the one to report.
            Err(error)
                if matches!(error.kind, ParseErrorKind::Unclosed { .. })
                    && errors
                        .iter()
                        .any(|earlier| earlier.span.start > error.span.start) => {}
            Err(error) => errors.push(error),
        }
        errors.sort_by_key(|error| error.span.start);
        Err(errors
            .into_iter()
            .map(|error| self.name_reserved_word(error))
            .collect())
    }

    /// Note `error` and read past the statement or module item it is in.
    /// `start` is the token that statement or item began at, of which at
    /// least one is read past. The constructs it opened before the mistake
    /// (`begin`, `case`, `fork`, `task`, `function`, `generate`, `specify`)
    /// are read to their closers, so a closer inside one is never taken for
    /// the item's end, nor what follows it for items of their own; with all
    /// of them closed, the reading stops after the next `;`, or after the
    /// closer of the last construct when no `else` follows it. A closer of a
    /// construct the item is inside, and `endmodule`, are left to it. A
    /// construct left unclosed, or a mistake at the end of the text, cannot
    /// be read past and is returned.
    fn recover(&mut self, error: ParseError, start: usize) -> Result<(), ParseError> {
        if matches!(error.kind, ParseErrorKind::Unclosed { .. }) || self.at_end() {
            return Err(error);
        }
        self.recovered.push(error);
        if self.pos == start {
            self.advance();
        }
        let mut depth = self.tokens[start..self.pos]
            .iter()
            .fold(0_usize, |depth, token| {
                if opens_construct(token.kind) {
                    depth + 1
                } else if closes_construct(token.kind) {
                    depth.saturating_sub(1)
                } else {
                    depth
                }
            });
        while !self.at_end() {
            let kind = self.current().kind;
            if kind == TokenKind::Endmodule || self.sv_word("endinterface") {
                return Ok(());
            }
            if kind == TokenKind::Semicolon && depth == 0 {
                self.advance();
                return Ok(());
            }
            if opens_construct(kind) {
                depth += 1;
            } else if closes_construct(kind) {
                if depth == 0 {
                    return Ok(());
                }
                depth -= 1;
                if depth == 0 {
                    self.advance();
                    if self.check(TokenKind::Else) {
                        continue;
                    }
                    return Ok(());
                }
            }
            self.advance();
        }
        Ok(())
    }

    /// A parse error at a SystemVerilog reserved word outside the subset
    /// this compiler reads, restated as the refusal of that word: whatever
    /// production stopped there, the word is what the author has to remove.
    fn name_reserved_word(&self, error: ParseError) -> ParseError {
        let index = self
            .tokens
            .partition_point(|token| token.span.start < error.span.start);
        let generic = matches!(
            error.kind,
            ParseErrorKind::Expected { .. }
                | ParseErrorKind::UnexpectedToken(_)
                | ParseErrorKind::UnsupportedConstruct { .. }
                | ParseErrorKind::InvalidPort
                | ParseErrorKind::InvalidExpression
        );
        match self.tokens.get(index) {
            Some(token)
                if generic
                    && token.kind == TokenKind::SvReserved
                    && token.span.start == error.span.start =>
            {
                ParseError::new(
                    ParseErrorKind::SvOutsideSubset {
                        word: token.text.clone().unwrap_or_default(),
                    },
                    token.span,
                )
            }
            _ => error,
        }
    }

    fn parse_items(&mut self) -> Result<SourceFile, ParseError> {
        let start_span = self.current_span();
        let mut items = Vec::new();
        let mut unit_values = false;
        let mut deferred = Vec::new();
        let mut configs = Vec::new();
        let mut primitives = Vec::new();
        let mut paramsets = Vec::new();
        let mut spectra = crate::noise_spectrum::Resources::new();
        let mut unit_time = time_declarations::Declarations::default();
        let mut unit_started = false;

        while !self.at_end() {
            if self.check(TokenKind::KeywordSet) {
                self.language = self
                    .current()
                    .text
                    .as_deref()
                    .and_then(crate::keyword_sets::KeywordSet::from_marker)
                    .unwrap_or_default()
                    .language();
                self.advance();
                continue;
            }
            // Skip directives for now (handled by preprocessor)
            if self.check(TokenKind::Directive) {
                self.skip_directive()?;
                continue;
            }

            if self.check_identifier_text("__rspice_default_nettype") {
                self.parse_default_nettype()?;
                continue;
            }
            // `` `resetall `` also ends an `` `unconnected_drive ``.
            if self.check_identifier_text("__rspice_nounconnected_drive") {
                self.advance();
                self.expect(TokenKind::Semicolon)?;
                self.unconnected_drive = None;
                continue;
            }
            if self.check_identifier_text(crate::preprocessor::LIBRARY_MARKER) {
                self.parse_library_marker()?;
                continue;
            }
            if self.check_identifier_text(crate::preprocessor::LIBRARY_ORDER_MARKER) {
                self.parse_library_order_marker()?;
                continue;
            }
            if self.check_identifier_text(crate::noise_spectrum::MARKER) {
                self.parse_noise_data(&mut spectra)?;
                continue;
            }

            // Attribute instances may precede any top-level item
            let attributes = self.parse_attributes()?;

            if self.check_identifier_text("__rspice_timescale") {
                if !attributes.is_empty() {
                    return Err(self.error(ParseErrorKind::UnexpectedToken(
                        "attributes before `timescale`".into(),
                    )));
                }
                self.parse_time_scale()?;
                continue;
            } else if self.check_identifier_text("__rspice_default_transition") {
                if !attributes.is_empty() {
                    return Err(self.error(ParseErrorKind::UnexpectedToken(
                        "attributes before `default_transition`".to_string(),
                    )));
                }
                items.push(Item::DefaultTransition(
                    self.parse_default_transition_directive()?,
                ));
                continue;
            } else if self.check_identifier_text("__rspice_default_discipline") {
                if !attributes.is_empty() {
                    return Err(self.error(ParseErrorKind::UnexpectedToken(
                        "attributes before `default_discipline`".to_string(),
                    )));
                }
                items.push(Item::DefaultDiscipline(
                    self.parse_default_discipline_directive()?,
                ));
                continue;
            }
            if attributes.is_empty() && self.at_time_declaration() {
                self.time_declaration(&mut unit_time, unit_started)?;
                continue;
            }
            if !unit_started {
                self.time_scale = unit_time.resolve(self.time_scale)?;
                unit_started = true;
            }
            if self.check(TokenKind::Package) {
                let unit = self.time_scale;
                self.time_scale = self.directive_time_scale.unwrap_or(unit);
                items.push(Item::Package(self.parse_package()?));
                self.time_scale = unit;
            } else if self.check(TokenKind::Import) {
                items.extend(
                    self.parse_import_declaration()?
                        .into_iter()
                        .map(|import| Item::UnitItem(UnitItem::Import(import))),
                );
            } else if self.at_typedef() {
                let mut parameters = Vec::new();
                let ty = self.parse_typedef(&mut parameters)?;
                items.push(Item::UnitItem(UnitItem::Typedef(ty)));
                items.extend(
                    parameters
                        .into_iter()
                        .map(|p| Item::UnitItem(UnitItem::Parameter(Box::new(p)))),
                );
            } else if self.sv_word("const") {
                items.push(Item::UnitItem(UnitItem::Const(Box::new(
                    self.parse_const_variable(None, None)?,
                ))));
            } else if self.check(TokenKind::Nettype) {
                items.push(Item::UnitItem(UnitItem::Nettype(
                    self.parse_nettype_declaration()?,
                )));
            } else if self.language == SourceLanguage::SystemVerilog
                && matches!(
                    self.current().kind,
                    TokenKind::Parameter | TokenKind::Localparam
                )
            {
                items.extend(
                    self.parse_parameter(&attributes)?
                        .into_iter()
                        .map(|parameter| Item::UnitItem(UnitItem::Parameter(Box::new(parameter)))),
                );
            } else if self.check(TokenKind::Module)
                || self.check(TokenKind::Macromodule)
                || self.sv_word("interface")
            {
                let mut module = self.parse_module(unit_time.precision)?;
                let mut combined_attributes = attributes;
                combined_attributes.append(&mut module.attributes);
                module.attributes = combined_attributes;
                module.library = self.library.clone();
                if module.language == SourceLanguage::SystemVerilog
                    && (unit_values || !module.imports.is_empty())
                    && (!module.instances.is_empty()
                        || !module.gate_terminals.is_empty()
                        || !module.continuous_assigns.is_empty()
                        || !module.generates.is_empty())
                {
                    deferred.push((items.len(), self.last_routine_default));
                } else {
                    self.finish_module(&mut module, self.last_routine_default, None)?;
                }
                items.push(Item::Module(module));
            } else if self.sv_word("bind") {
                if !attributes.is_empty() {
                    return Err(self.unsupported_current("attributes on bind directives"));
                }
                self.parse_bind(None)?;
            } else if self.at_config_declaration() {
                if !attributes.is_empty() {
                    return Err(self.error(ParseErrorKind::UnexpectedToken(
                        "attributes before `config`".to_string(),
                    )));
                }
                configs.push(self.parse_config()?);
            } else if self.check(TokenKind::Connectmodule) {
                // Verilog-AMS LRM 2.4 Syntax 7-4 makes `connectmodule` a third
                // `module_keyword`, so the body and the `endmodule` terminator
                // are a module's. Nothing here is specific to the connect
                // module beyond which `Item` it lands in.
                let mut module = self.parse_module(unit_time.precision)?;
                let mut combined_attributes = attributes;
                combined_attributes.append(&mut module.attributes);
                module.attributes = combined_attributes;
                self.finish_module(&mut module, self.last_routine_default, None)?;
                items.push(Item::ConnectModule(module));
            } else if self.check(TokenKind::Connectrules) {
                if !attributes.is_empty() {
                    return Err(self.error(ParseErrorKind::UnexpectedToken(
                        "attributes before `connectrules`".to_string(),
                    )));
                }
                items.push(Item::ConnectRules(self.parse_connect_rules()?));
            } else if self.at_paramset() {
                paramsets.push(self.parse_paramset(attributes)?);
            } else if self.check(TokenKind::Discipline) {
                items.push(Item::Discipline(self.parse_discipline()?));
            } else if self.check(TokenKind::Nature) {
                items.push(Item::Nature(self.parse_nature()?));
            } else if self.check(TokenKind::Eof) {
                break;
            } else if attributes.is_empty() && self.check(TokenKind::Semicolon) {
                // IEEE 1800-2017's empty description item: a stray `;`, most
                // often written as `endmodule;`. Both reference simulators
                // accept it in a `.v` source, and it declares nothing.
                self.advance();
            } else if self.at_primitive() {
                let start = self.current_span();
                let primitive = self.parse_primitive()?;
                // IEEE 1364-2005 section 4.11: the definitions name space
                // holds one definition of a name.
                if primitives
                    .iter()
                    .any(|defined: &udp::UdpDefinition| defined.name == primitive.name)
                {
                    return Err(ParseError::new(
                        ParseErrorKind::Duplicate {
                            kind: "primitive".to_string(),
                            name: primitive.name.to_string(),
                        },
                        start,
                    ));
                }
                primitives.push(primitive);
            } else if Self::is_digital_construct_keyword(self.current().kind) {
                // `connectmodule`, `always`, ... at file scope.
                return Err(self.unsupported_ams_construct());
            } else {
                return Err(self.error(ParseErrorKind::UnexpectedToken(self.current().describe())));
            }
            unit_values |= matches!(items.last(), Some(Item::UnitItem(_)));
        }
        if !unit_started {
            unit_time.resolve(self.time_scale)?;
        }
        // A package may follow its importer in the prepared compilation unit.
        // Resolve potential implicit wires before expanding any affected scope.
        if !deferred.is_empty() {
            let values = implicit_nets::ExternalValues::collect(&items);
            for (index, last_default) in deferred {
                let Item::Module(module) = &mut items[index] else {
                    unreachable!()
                };
                self.finish_module(module, last_default, Some(&values))?;
            }
        }
        // A primitive may be declared after the modules that instantiate it.
        udp::expand_instances(&mut items, &primitives)?;
        self.bind_paramsets(paramsets, &mut items)?;
        if !spectra.is_empty() {
            let resources = std::sync::Arc::new(spectra);
            for item in &mut items {
                if let Item::Module(module) | Item::ConnectModule(module) = item {
                    module.noise_resources = Some(resources.clone());
                }
            }
        }

        let end_span = self.previous_span();
        Ok(SourceFile {
            named_arguments: std::mem::take(&mut self.named_arguments),
            items,
            configs,
            library_order: self.library_order.take(),
            ignored_directives: std::mem::take(&mut self.ignored_directives),
            binds: std::mem::take(&mut self.binds),
            span: start_span.extend(end_span),
        })
    }

    /// Read the provider snapshot once even when many calls share its bytes.
    fn parse_noise_data(
        &mut self,
        resources: &mut crate::noise_spectrum::Resources,
    ) -> Result<(), ParseError> {
        self.advance();
        self.expect(TokenKind::LParen)?;
        let name = self
            .expect(TokenKind::StringLiteral)?
            .text
            .clone()
            .unwrap_or_default();
        self.expect(TokenKind::Comma)?;
        let content: std::sync::Arc<str> = self
            .expect(TokenKind::StringLiteral)?
            .text
            .as_deref()
            .unwrap_or_default()
            .into();
        while self.match_token(TokenKind::Comma) {
            let token = self.expect(TokenKind::IntegerLiteral)?;
            let offset = token
                .text
                .as_deref()
                .and_then(|value| value.parse::<u32>().ok())
                .ok_or_else(|| ParseError::new(ParseErrorKind::InvalidExpression, token.span))?;
            if resources
                .entry(offset)
                .or_default()
                .insert(name.as_str().into(), content.clone())
                .is_some()
            {
                return Err(ParseError::new(
                    ParseErrorKind::Duplicate {
                        kind: "spectrum".into(),
                        name,
                    },
                    token.span,
                ));
            }
        }
        self.expect(TokenKind::RParen)?;
        self.expect(TokenKind::Semicolon)?;
        Ok(())
    }

    fn check_identifier_text(&self, expected: &str) -> bool {
        self.check(TokenKind::Identifier) && self.current().text.as_deref() == Some(expected)
    }

    // Keep the token distinct from reg. On a port the direction and any
    // explicit net kind determine ownership independently of the data type.
    fn sv_logic(&self) -> bool {
        self.check(TokenKind::SvReserved) && self.current().text.as_deref() == Some("logic")
    }

    fn sv_var(&self) -> bool {
        self.check(TokenKind::SvReserved) && self.current().text.as_deref() == Some("var")
    }

    fn sv_integral(&self) -> Option<SvIntegralType> {
        Self::integral_token(self.current())
    }

    fn integral_token(token: &Token) -> Option<SvIntegralType> {
        if token.kind != TokenKind::SvReserved {
            return None;
        }
        Some(match token.text.as_deref()? {
            "logic" => SvIntegralType::Logic,
            "bit" => SvIntegralType::Bit,
            "byte" => SvIntegralType::Byte,
            "shortint" => SvIntegralType::ShortInt,
            "int" => SvIntegralType::Int,
            "longint" => SvIntegralType::LongInt,
            _ => return None,
        })
    }

    /// The default for `var` with implicit data type is logic.
    fn take_sv_variable_type(&mut self) -> Option<SvIntegralType> {
        let var = self.sv_var();
        if var {
            self.advance();
        }
        if let Some(ty) = self.sv_integral() {
            self.advance();
            Some(ty)
        } else if var {
            self.match_token(TokenKind::Reg);
            Some(SvIntegralType::Logic)
        } else {
            None
        }
    }

    fn sv_integral_shape(
        &mut self,
        ty: SvIntegralType,
        span: Span,
    ) -> Result<(Signedness, Option<VectorRange>), ParseError> {
        let sign = if ty.atom_width().is_some()
            && !matches!(self.current().kind, TokenKind::Signed | TokenKind::Unsigned)
        {
            Signedness::Signed
        } else {
            self.parse_signedness()
        };
        let range = match ty.atom_width() {
            Some(width) => {
                if self.check(TokenKind::LBracket) {
                    return Err(ParseError::expected(
                        format!(
                            "an identifier after `{}` (integer atoms have a fixed width)",
                            ty.keyword()
                        ),
                        self.current().describe(),
                        self.current_span(),
                    ));
                }
                Some(digital_routines::fixed_range(width - 1, span))
            }
            None => self.parse_optional_vector_range()?,
        };
        Ok((sign, range))
    }

    fn parse_default_nettype(&mut self) -> Result<(), ParseError> {
        let start = self.current_span().start;
        self.advance();
        self.expect(TokenKind::LParen)?;
        let kind = implicit_nets::default_type(
            self.current().text.as_deref().unwrap_or(""),
            self.current_span(),
        )?;
        self.advance();
        self.expect(TokenKind::RParen)?;
        self.expect(TokenKind::Semicolon)?;
        self.net_defaults.push((start, kind));
        Ok(())
    }

    fn parse_time_scale(&mut self) -> Result<(), ParseError> {
        fn exponent(parser: &mut Parser<'_>) -> Result<i8, ParseError> {
            let negative = parser.check(TokenKind::Minus);
            if negative {
                parser.advance();
            }
            let token = parser.expect(TokenKind::IntegerLiteral)?;
            let magnitude = token
                .text
                .as_deref()
                .and_then(|value| value.parse::<i8>().ok())
                .ok_or_else(|| {
                    parser.error(ParseErrorKind::UnexpectedToken(
                        "invalid time exponent".into(),
                    ))
                })?;
            Ok(if negative { -magnitude } else { magnitude })
        }
        self.advance();
        self.expect(TokenKind::LParen)?;
        if self.match_token(TokenKind::RParen) {
            self.expect(TokenKind::Semicolon)?;
            self.directive_time_scale = None;
            return Ok(());
        }
        let unit = exponent(self)?;
        self.expect(TokenKind::Comma)?;
        let precision = exponent(self)?;
        self.expect(TokenKind::RParen)?;
        self.expect(TokenKind::Semicolon)?;
        self.directive_time_scale = Some(
            crate::time_scale::ModuleTimeScale::new(unit, precision)
                .map_err(|detail| self.error(ParseErrorKind::UnexpectedToken(detail.into())))?,
        );
        Ok(())
    }

    fn parse_default_transition_directive(
        &mut self,
    ) -> Result<DefaultTransitionDirective, ParseError> {
        let start = self.current_span();
        self.advance();
        self.expect(TokenKind::LParen)?;
        let value = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;
        self.expect(TokenKind::Semicolon)?;
        Ok(DefaultTransitionDirective {
            value,
            span: start.extend(self.previous_span()),
        })
    }

    fn parse_default_discipline_directive(
        &mut self,
    ) -> Result<DefaultDisciplineDirective, ParseError> {
        let start = self.current_span();
        self.advance();
        self.expect(TokenKind::LParen)?;
        let discipline = if self.check(TokenKind::RParen) {
            None
        } else {
            Some(self.expect_discipline_name("default discipline")?)
        };
        let qualifier = if self.check(TokenKind::RParen) {
            None
        } else {
            let word = self.current().text.as_deref().unwrap_or_default();
            if !matches!(
                word,
                "integer"
                    | "real"
                    | "reg"
                    | "wreal"
                    | "wire"
                    | "tri"
                    | "wand"
                    | "triand"
                    | "wor"
                    | "trior"
                    | "trireg"
                    | "tri0"
                    | "tri1"
                    | "supply0"
                    | "supply1"
            ) {
                return Err(self.error(ParseErrorKind::UnexpectedToken(format!(
                    "invalid `default_discipline qualifier '{word}' (Verilog-AMS Syntax 10-1)"
                ))));
            }
            let word = SmolStr::new(word);
            self.advance();
            Some(word)
        };
        self.expect(TokenKind::RParen)?;
        self.expect(TokenKind::Semicolon)?;
        Ok(DefaultDisciplineDirective {
            discipline,
            qualifier,
            span: start.extend(self.previous_span()),
        })
    }

    /// Parse a `connectrules` … `endconnectrules` block.
    ///
    /// Verilog-AMS LRM 2.4 Syntax 7-5 and grammar A.1.8.
    fn parse_connect_rules(&mut self) -> Result<ConnectRulesDecl, ParseError> {
        let start = self.current_span();
        self.advance(); // `connectrules`
        let name = self.expect_identifier("connectrules name")?;
        self.expect(TokenKind::Semicolon)?;

        let mut items = Vec::new();
        while !self.check(TokenKind::Endconnectrules) && !self.at_end() {
            if !self.check(TokenKind::Connect) {
                return Err(self.error(ParseErrorKind::UnexpectedToken(format!(
                    "{} in a connectrules block, which holds `connect` statements only",
                    self.current().describe()
                ))));
            }
            items.push(if self.connect_statement_is_resolution() {
                ConnectRulesItem::Resolution(self.parse_connect_resolution()?)
            } else {
                ConnectRulesItem::Insertion(self.parse_connect_insertion()?)
            });
        }
        self.expect(TokenKind::Endconnectrules)?;

        Ok(ConnectRulesDecl {
            name: name.into(),
            items,
            span: start.extend(self.previous_span()),
        })
    }

    /// Which of Syntax 7-5's two `connectrules_item` forms the statement under
    /// the cursor is.
    ///
    /// Both open with `connect` followed by an identifier, so the forms cannot
    /// be told apart from a single token of lookahead — `connect d2a merged …`
    /// and `connect cmos3, cmos4 resolveto …` agree for two tokens. The
    /// keyword that distinguishes them is `resolveto`, and it always precedes
    /// the statement's `;`, so scanning to the first of the two settles it
    /// without backtracking.
    fn connect_statement_is_resolution(&self) -> bool {
        let mut pos = self.pos;
        while let Some(token) = self.tokens.get(pos) {
            match token.kind {
                TokenKind::Resolveto => return true,
                TokenKind::Semicolon | TokenKind::Eof => return false,
                _ => pos += 1,
            }
        }
        false
    }

    /// Syntax 7-6's `connect_insertion`.
    fn parse_connect_insertion(&mut self) -> Result<ConnectInsertion, ParseError> {
        let start = self.current_span();
        self.advance(); // `connect`
        let connect_module = self.expect_identifier("connect module name")?;

        let mode = match self.current().kind {
            TokenKind::Merged => {
                self.advance();
                Some(ConnectMode::Merged)
            }
            TokenKind::Split => {
                self.advance();
                Some(ConnectMode::Split)
            }
            _ => None,
        };

        // Section 7.7.3's parameter passing attribute, which is spelled as an
        // instance's `parameter_value_assignment` and parses as one.
        let parameters = if self.match_token(TokenKind::Hash) {
            self.parse_instance_parameter_overrides()?
        } else {
            Vec::new()
        };

        let port_overrides = if self.check(TokenKind::Semicolon) {
            None
        } else {
            let first = self.parse_connect_port_override()?;
            self.expect(TokenKind::Comma)?;
            let second = self.parse_connect_port_override()?;
            if first.direction.is_some() != second.direction.is_some() {
                return Err(self.error(ParseErrorKind::UnsupportedConstruct {
                    context: "connect port overrides".to_string(),
                    found: "one directed and one undirected discipline; Verilog-AMS LRM 2.4 \
                            Syntax 7-6 admits either two bare disciplines or two directed ones, \
                            never a mixture"
                        .to_string(),
                }));
            }
            Some(ConnectPortOverrides { first, second })
        };
        self.expect(TokenKind::Semicolon)?;

        Ok(ConnectInsertion {
            connect_module: connect_module.into(),
            mode,
            parameters,
            port_overrides,
            span: start.extend(self.previous_span()),
        })
    }

    fn parse_connect_port_override(&mut self) -> Result<ConnectPortOverride, ParseError> {
        let start = self.current_span();
        let direction = match self.current().kind {
            TokenKind::Input => {
                self.advance();
                Some(PortDirection::Input)
            }
            TokenKind::Output => {
                self.advance();
                Some(PortDirection::Output)
            }
            TokenKind::Inout => {
                self.advance();
                Some(PortDirection::Inout)
            }
            _ => None,
        };
        let discipline = self.expect_discipline_name("connect port discipline")?;
        Ok(ConnectPortOverride {
            direction,
            discipline,
            span: start.extend(self.previous_span()),
        })
    }

    /// Syntax 7-7's `connect_resolution`.
    fn parse_connect_resolution(&mut self) -> Result<ConnectResolution, ParseError> {
        let start = self.current_span();
        self.advance(); // `connect`

        let mut disciplines = vec![self.expect_discipline_name("resolved discipline")?];
        while !self.check(TokenKind::Resolveto) {
            // A.1.8 separates the list with commas. Figures 7-2 through 7-5
            // write the same lists with spaces, so the separator is accepted as
            // optional rather than reading the standard's own examples as
            // errors.
            self.match_token(TokenKind::Comma);
            if self.check(TokenKind::Resolveto) {
                break;
            }
            disciplines.push(self.expect_discipline_name("resolved discipline")?);
        }
        self.expect(TokenKind::Resolveto)?;

        let target = if self.match_token(TokenKind::Exclude) {
            ConnectResolveTarget::Exclude
        } else {
            ConnectResolveTarget::Discipline(self.expect_discipline_name("resolution target")?)
        };
        self.expect(TokenKind::Semicolon)?;

        Ok(ConnectResolution {
            disciplines,
            target,
            span: start.extend(self.previous_span()),
        })
    }

    /// A discipline name in a connect statement.
    ///
    /// `electrical`, `voltage`, and `current` have token kinds of their own
    /// because a net declaration begins with them, so a bare
    /// `expect_identifier` would refuse the one discipline every connect rule
    /// in practice names.
    fn expect_discipline_name(&mut self, context: &str) -> Result<SmolStr, ParseError> {
        match self.current().kind {
            TokenKind::Electrical | TokenKind::Voltage | TokenKind::Current => {
                let text = self.current().text.clone().unwrap_or_else(|| {
                    self.current().kind.spelling().trim_matches('\'').to_owned()
                });
                self.advance();
                Ok(text.into())
            }
            _ => Ok(self.expect_identifier(context)?.into()),
        }
    }

    fn sv_word(&self, word: &str) -> bool {
        self.language == SourceLanguage::SystemVerilog
            && self.check(TokenKind::SvReserved)
            && self.current().text.as_deref() == Some(word)
    }

    /// Parse a module or a concrete interface definition.
    fn parse_module(&mut self, compilation_precision: Option<i8>) -> Result<Module, ParseError> {
        let start = self.current_span();
        let interface = self.sv_word("interface");
        let ordinary = self.check(TokenKind::Module);
        self.advance();

        let name = self.expect_identifier("module name")?;
        // Process identity is per module, so the counter restarts here.
        self.next_process_id = 0;
        self.hierarchical_names.clear();
        self.pattern_targets.names.clear();
        self.pattern_targets.locals.clear();
        self.pattern_cast = false;
        self.named_cast = false;
        self.clockvars.clear();
        self.default_clocking = None;
        self.escaped_cell_names.clear();
        self.reference_symbols.clear();
        let mut module = Module::new(name, start);
        module.is_interface = interface;
        module.time_scale = self.directive_time_scale.unwrap_or(self.time_scale);
        module.compilation_precision = compilation_precision;
        module.unconnected_drive = self.unconnected_drive;
        module.language = self.language;
        let first_token = self.pos;
        // IEEE 1800-2017 section 26.4: imports in the header precede the
        // parameter and port lists, which may use what they import.
        while self.check(TokenKind::Import) {
            let imports = self.parse_import_declaration()?;
            module.imports.extend(imports);
        }

        let inherited = self.time_scale;
        let mut declarations = self.module_time_scope(&mut module)?;
        self.time_scale = module.time_scale;
        let port_parameters = if self.check(TokenKind::Hash) {
            self.parse_parameter_port_list(&mut module)?;
            Some(module.parameters.len())
        } else {
            None
        };

        // Optional port list
        let mut mappings = Vec::new();
        if self.check(TokenKind::LParen) {
            self.parse_port_list(&mut module, &mut mappings)?;
        }
        module.attributes = self.parse_attributes()?;
        self.expect(TokenKind::Semicolon)?;
        self.pos = self.pos.max(declarations.after_prefix);

        // Module body
        loop {
            if (interface && self.sv_word("endinterface"))
                || (!interface && self.check(TokenKind::Endmodule))
            {
                break;
            }
            if self.at_end() {
                return Err(ParseError::new(
                    ParseErrorKind::Unclosed {
                        construct: if interface {
                            format!("interface '{}'", module.name)
                        } else {
                            format!("module '{}'", module.name)
                        },
                        terminator: if interface {
                            "'endinterface'"
                        } else {
                            "'endmodule'"
                        },
                        found: self.current().describe(),
                    },
                    start,
                ));
            }
            if self.at_time_declaration() {
                self.time_declaration(&mut declarations, true)?;
                continue;
            }
            if (ordinary || interface)
                && (self.sv_word("clocking")
                    || self.check(TokenKind::Default)
                        && self.language == SourceLanguage::SystemVerilog
                        && self.tokens.get(self.pos + 1).is_some_and(|t| {
                            t.kind == TokenKind::SvReserved && t.text.as_deref() == Some("clocking")
                        }))
            {
                self.parse_clocking(&mut module)?;
                continue;
            }
            if ordinary && self.sv_word("bind") {
                self.parse_bind(Some(module.name.clone()))?;
                continue;
            }
            if interface && self.sv_word("modport") {
                self.parse_modports(&mut module)?;
                continue;
            }
            let start = self.pos;
            if let Err(error) = self.parse_module_item(&mut module) {
                self.parameter_scopes.clear();
                self.recover(error, start)?;
            }
        }

        self.advance();
        self.parse_end_label(
            if interface { "interface" } else { "module" },
            Some(&module.name),
        )?;
        self.time_scale = inherited;
        module.span = start.extend(self.previous_span());
        // IEEE 1364-2005 section 12.2: with a parameter port list, a
        // `parameter` the body declares is a local parameter, which no
        // override reaches. Declaration order is kept for their dependencies.
        if !module.scoped_parameters.is_empty() {
            module
                .parameters
                .sort_by_key(|p| module.scoped_parameters.contains(&p.name));
        }
        let exposed = module
            .parameters
            .partition_point(|p| !scoped_parameter(&module, &p.name));
        if let Some(ported) = port_parameters
            && exposed > ported
        {
            let local: Vec<_> = module.parameters.drain(ported..exposed).collect();
            module.localparams.extend(local);
            module
                .localparams
                .sort_by_key(|parameter| parameter.span.start);
        }

        if module.language == SourceLanguage::SystemVerilog {
            if !self.pattern_targets.names.is_empty() {
                self.mark_pattern_vectors(&mut module);
                module.pattern_targets = Some(std::sync::Arc::new(std::mem::take(
                    &mut self.pattern_targets,
                )));
            }
            module.identifier_uses = self.identifier_uses(first_token);
            module.has_type_casts = self.pattern_cast || self.named_cast;
            module.needs_pattern_types = self.pattern_cast
                || self.tokens[first_token..self.pos].windows(3).any(|s| {
                    s[0].kind == TokenKind::AssignmentPatternStart && s[2].kind == TokenKind::Colon
                });
            module.queries_bits = self.tokens[first_token..self.pos].iter().any(|token| {
                (token.kind == TokenKind::SvReserved && token.text.as_deref() == Some("foreach"))
                    || token.kind == TokenKind::SystemIdentifier
                        && token.text.as_deref().is_some_and(|name| {
                            name == "$bits" || ArrayQuery::from_name(name).is_some()
                        })
            });
        }
        self.default_clocking = None;
        self.clockvars.clear();
        module.hierarchical_names = std::mem::take(&mut self.hierarchical_names);
        Self::check_interface_names(&mut module)?;
        port_mappings::lower(&mut module, mappings)?;
        module.reserved_identifiers = self.authored_identifiers.clone();
        module.escaped_cell_names = std::mem::take(&mut self.escaped_cell_names);
        Ok(module)
    }

    /// SV closing labels repeat the opening name. Check them during
    /// parsing, including blocks that specialization may later discard.
    fn parse_end_label(&mut self, construct: &str, name: Option<&str>) -> Result<(), ParseError> {
        if self.language != SourceLanguage::SystemVerilog || !self.match_token(TokenKind::Colon) {
            return Ok(());
        }
        let label = self.expect_identifier("end label")?;
        if Some(label.as_str()) == name {
            return Ok(());
        }
        let detail = match name {
            Some(expected) => {
                format!("the end label `{label}` does not match {construct} `{expected}`")
            }
            None => format!("the end label `{label}` has no matching {construct} name"),
        };
        Err(ParseError::new(
            ParseErrorKind::UnexpectedToken(detail),
            self.previous_span(),
        ))
    }

    fn finish_module(
        &mut self,
        module: &mut Module,
        last_default: Option<u32>,
        values: Option<&implicit_nets::ExternalValues>,
    ) -> Result<(), ParseError> {
        implicit_nets::declare(module, &self.net_defaults, values)?;

        // IEEE 1364-2005 section 12.4 elaborates a generate region into module
        // items, once, from constants. Doing it here means every later pass
        // reads the module the author would have had to write by hand, and
        // needs no arm for a construct that contributes no run-time behaviour
        // of its own.
        if !self.elaborates {
            scope_rules::reject_block_name_collisions(module)?;
            return Ok(());
        }
        // With no structural expansion, size single-axis patterns once the
        // module has its imported constants and named types. This also avoids
        // copying an entire module for a constant-width vector assignment.
        let needs_template = pending_expansion(module)
            || !module.hierarchical_names.is_empty()
            || (!module.packed_rows.is_empty()
                && (!module.type_parameters.is_empty()
                    || module.packed_rows.values().any(|inner| !inner.is_empty())));
        if needs_template && module.language == SourceLanguage::SystemVerilog {
            let extent = module.span.start..module.span.end;
            if last_default.is_some_and(|site| extent.contains(&site))
                || self.named_arguments.range(extent).next().is_some()
            {
                generate::bind_before_generate(module, &mut self.named_arguments)?;
            }
        }
        let template = needs_template.then(|| {
            Box::new(GenerateTemplate {
                defparams: Vec::new(),
                module: module.clone(),
                next_process_id: self.next_process_id,
            })
        });
        scope_rules::reject_block_name_collisions(module)?;
        // A type-dependent generate (for example $bits(T)) cannot be
        // evaluated before the lexical type declarations are bound.
        if needs_template
            && module.missing_parameter_value().is_none()
            && module.type_parameters.is_empty()
            && !patterns_need_types(module)
            && !defer_named_types(module, values.is_some())
        {
            generate::expand(module, &mut self.next_process_id)?;
        }
        module.generate_template = template;
        Ok(())
    }

    /// Parse port list: (port1, port2, ...) or ANSI style
    /// (inout electrical p, inout electrical n)
    fn parse_port_list(
        &mut self,
        module: &mut Module,
        mappings: &mut Vec<port_mappings::Mapping>,
    ) -> Result<(), ParseError> {
        self.expect(TokenKind::LParen)?;

        // Direction/discipline carried forward for ANSI-style bare names
        let mut ansi_context: Option<PortContext> = None;
        let mut inherited_interface = false;
        let mut seen = std::collections::HashSet::new();

        if !self.check(TokenKind::RParen) {
            loop {
                // IEEE 1364-2005 A.1.4: an ANSI port declaration may open with
                // attribute instances. A plain port name takes none.
                let attributes_span = self.current_span();
                let mut attributes = self.parse_attributes()?;
                let span = self.current_span();
                if self.language == SourceLanguage::SystemVerilog
                    && self.interface_port(module, inherited_interface)?
                {
                    ansi_context = None;
                    inherited_interface = true;
                    if self.match_token(TokenKind::Comma) {
                        continue;
                    }
                    break;
                }
                inherited_interface = false;
                // An ANSI declaration can repeat a kind or type without
                // restating the direction. Only a bare name inherits all
                // three properties (IEEE 1800-2017 section 23.2.2.3).
                let typed = self.language == SourceLanguage::SystemVerilog
                    && (self.sv_var()
                        || self.named_port_type_follows()
                        || self.sv_integral().is_some()
                        || Self::four_state_atom(self.current())
                        || matches!(
                            self.current().kind,
                            TokenKind::Wire
                                | TokenKind::Reg
                                | TokenKind::Signed
                                | TokenKind::Unsigned
                                | TokenKind::LBracket
                        ));
                if !attributes.is_empty()
                    && !typed
                    && !matches!(
                        self.current().kind,
                        TokenKind::Input | TokenKind::Output | TokenKind::Inout
                    )
                {
                    return Err(ParseError::expected(
                        "a port direction after the attribute instance; attributes belong to a \
                         port declaration (IEEE 1364-2005 A.1.4)"
                            .to_string(),
                        self.current().describe(),
                        attributes_span,
                    ));
                }

                let direction = match self.current().kind {
                    TokenKind::Input => {
                        self.advance();
                        Some(PortDirection::Input)
                    }
                    TokenKind::Output => {
                        self.advance();
                        Some(PortDirection::Output)
                    }
                    TokenKind::Inout => {
                        self.advance();
                        Some(PortDirection::Inout)
                    }
                    _ if typed && (module.ports.is_empty() || ansi_context.is_some()) => Some(
                        ansi_context
                            .as_ref()
                            .map_or(PortDirection::Inout, |context| context.direction),
                    ),
                    _ => None,
                };

                if let Some(direction) = direction {
                    ansi_context = Some(self.port_context(module, direction, span)?);
                    attributes.extend(self.parse_attributes()?);
                }
                if let Some(context) = &ansi_context {
                    let name: SmolStr = self.expect_identifier("port name")?.into();
                    // Only the packed shape is common to consecutive ports.
                    let dimensions = self.port_dimensions(
                        &name,
                        context.discipline.is_some(),
                        context.net_type,
                    )?;
                    if !context.inner.is_empty() {
                        module
                            .packed_rows
                            .insert(name.clone(), context.inner.clone());
                    }
                    module.ports.push(Port {
                        name: name.clone(),
                        span,
                    });
                    let initializers = self.parse_port_initializer(
                        context.direction,
                        context.net_type,
                        &name,
                        context.discipline.is_none(),
                    )?;
                    let mut declaration = PortDeclaration {
                        direction: context.direction,
                        discipline: context.discipline.clone(),
                        range: context.range.clone(),
                        signedness: context.signedness,
                        net_type: context.net_type,
                        nettype: context.nettype.clone(),
                        names: vec![name],
                        initializers,
                        attributes,
                        span: span.extend(self.previous_span()),
                    };
                    Self::expand_port_net_type(module, &mut declaration, [dimensions]);
                    module.port_declarations.push(declaration);
                } else {
                    self.parse_non_ansi_port(module, mappings, &mut seen)?;
                }

                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
        }

        self.expect(TokenKind::RParen)?;
        Ok(())
    }

    /// Parse one or more attribute instances: (* name = value, ... *)
    ///
    /// Attribute values are restricted to simple constants (string, number,
    /// identifier, optionally negated or parenthesized). A full expression
    /// parser would consume the closing `*)` as a multiplication.
    ///
    /// Cadence's typed form is read too: each entry may open with a type
    /// keyword and end with a semicolon, `(* integer inh_conn_prop_name =
    /// "vdd"; integer inh_conn_def_value = "vdd"; *)`. The type names how
    /// Cadence stores the value and changes nothing here.
    fn parse_attributes(&mut self) -> Result<Vec<Attribute>, ParseError> {
        let mut attrs = Vec::new();

        while self.check(TokenKind::LParen) && self.peek_is(TokenKind::Star) {
            self.advance(); // consume '('
            self.advance(); // consume '*'

            loop {
                // Allow an empty instance or trailing comma: (* *)
                if self.check(TokenKind::Star) && self.peek_is(TokenKind::RParen) {
                    break;
                }

                if matches!(
                    self.current().kind,
                    TokenKind::Integer | TokenKind::Real | TokenKind::String
                ) && self.peek_is(TokenKind::Identifier)
                {
                    self.advance(); // consume the Cadence entry's type
                }
                let span = self.current_span();
                let name = self.expect_identifier("attribute name")?;
                let value = if self.match_token(TokenKind::Assign_) {
                    Some(self.parse_expression()?)
                } else {
                    None
                };

                attrs.push(Attribute {
                    name: name.into(),
                    value,
                    span,
                });

                if self.match_token(TokenKind::Comma) || self.match_token(TokenKind::Semicolon) {
                    continue;
                }
                // Xyce's canonical compact-model sources also use the
                // Verilog-AMS attribute form with whitespace-separated
                // entries: `(* name=value other=value *)`.
                if self.check(TokenKind::Identifier) {
                    continue;
                }
                break;
            }

            self.expect(TokenKind::Star)?;
            self.expect(TokenKind::RParen)?;
        }

        Ok(attrs)
    }

    /// An operator's attributes have no simulation effect. Keep the ordinary
    /// expression path free of attribute allocation or parsing.
    #[inline]
    fn operator_attributes(&mut self) -> Result<(), ParseError> {
        if self.check(TokenKind::LParen) && self.peek_is(TokenKind::Star) {
            self.parse_attributes()?;
        }
        Ok(())
    }

    /// Parse a module item (declaration or statement)
    fn parse_module_item(&mut self, module: &mut Module) -> Result<(), ParseError> {
        if self.assertion_follows() || self.labeled_assertion_follows() {
            if self.deferred_assertion_follows() {
                // A static deferred assertion has an implicit always_comb
                // process, including time-zero activation and sensitivity.
                let id = DigitalProcessId(self.next_process_id);
                self.next_process_id += 1;
                let body = self.parse_assertion()?;
                self.parameter_scopes.finish(module);
                module.digital_processes.push(DigitalProcess {
                    id,
                    kind: DigitalProcessKind::AlwaysComb,
                    span: body.span(),
                    body,
                    generate_scope: None,
                });
                return Ok(());
            }
            return self.parse_concurrent_assertion(module);
        }
        if self.check(TokenKind::Module) || self.check(TokenKind::Macromodule) {
            return self.refuse_nested_module(module);
        }
        if self.check_identifier_text("__rspice_default_nettype") {
            return self.parse_default_nettype();
        }
        if self.check_identifier_text("specparam") {
            return self.parse_specparam(module);
        }
        if self.check(TokenKind::End) {
            return Err(self.error(ParseErrorKind::UnexpectedToken(
                "'end' with no 'begin' open: the block it closes has already ended".into(),
            )));
        }
        if self.check(TokenKind::Directive) {
            if matches!(
                self.current().text.as_deref(),
                Some("`default_nettype" | "`resetall")
            ) || self.at_ignored_directive()
            {
                return self.skip_directive();
            }
            return Err(self.unsupported_current("module item"));
        }
        // Attribute instances may precede any declaration
        let attributes = self.parse_attributes()?;
        scope_rules::reject_variable_attribute_values(module, &attributes)?;
        // Port and net declarations keep theirs: a connect module reads its
        // supply port's from them, and a mixed module's port carries
        // `supplySensitivity` to the converter on it.
        let nets_before = module.nets.len();

        match self.current().kind {
            TokenKind::SystemIdentifier
                if module.language == SourceLanguage::SystemVerilog
                    && matches!(
                        self.current().text.as_deref(),
                        Some("$fatal" | "$error" | "$warning" | "$info")
                    ) =>
            {
                // IEEE 1800-2017 section 20.11. Carry the task through the
                // same generate expansion and per-instance binding as a body.
                let body = self.parse_system_task_enable()?;
                let id = DigitalProcessId(self.next_process_id);
                self.next_process_id += 1;
                module.digital_processes.push(DigitalProcess {
                    id,
                    kind: DigitalProcessKind::Elaboration,
                    span: body.span(),
                    body,
                    generate_scope: None,
                });
            }
            TokenKind::Import => {
                let imports = self.parse_import_declaration()?;
                module.imports.extend(imports);
            }
            _ if self.at_typedef() => module
                .typedefs
                .push(self.parse_typedef(&mut module.localparams)?),
            _ if self.at_enum() || self.at_aggregate() => {
                self.parse_anonymous_declaration(module)?;
            }
            TokenKind::Nettype => {
                let nettype = self.parse_nettype_declaration()?;
                module.nettypes.push(nettype);
            }
            TokenKind::Identifier | TokenKind::EscapedIdentifier | TokenKind::SystemIdentifier
                if module.language == SourceLanguage::SystemVerilog
                    && self.at_typed_net_declaration() =>
            {
                let net = self.parse_typed_net_declaration(module)?;
                module.digital_nets.push(net);
            }
            TokenKind::Input | TokenKind::Output | TokenKind::Inout => {
                let (mut decl, dimensions) = self.parse_port_declaration(module)?;
                decl.attributes.splice(0..0, attributes.iter().cloned());
                Self::expand_port_net_type(module, &mut decl, dimensions);
                module.port_declarations.push(decl);
            }
            TokenKind::Parameter | TokenKind::Localparam if self.type_parameter_follows() => {
                let local = self.check(TokenKind::Localparam);
                self.parse_type_parameters(module, local, false)?;
                self.expect(TokenKind::Semicolon)?;
            }
            TokenKind::Parameter => {
                let params = self.parse_parameter_items(&attributes, false, Some(module))?;
                module.parameters.extend(params);
            }
            TokenKind::Localparam => {
                let params = self.parse_parameter_items(&attributes, false, Some(module))?;
                module.localparams.extend(params);
            }
            TokenKind::Aliasparam => {
                let alias = self.parse_aliasparam()?;
                module.aliasparams.push(alias);
            }
            TokenKind::Integer
                if self.peek_is(TokenKind::Unsigned)
                    && self.tokens.get(self.pos + 2).is_some_and(|next| {
                        matches!(
                            next.kind,
                            TokenKind::Identifier | TokenKind::EscapedIdentifier
                        )
                    }) =>
            {
                // SystemVerilog's explicitly unsigned integer is a four-state
                // 32-bit reg. The IR integer marker is reserved for signed
                // cross-domain values. Keep ordinary Verilog-A declarations
                // (including a variable named `unsigned`) on their own path.
                let start = self.current_span();
                self.advance();
                self.advance();
                let items = self.parse_digital_decl_items()?;
                module.digital_variables.push(DigitalVariableDecl {
                    local_packed: None,
                    const_lifetime: None,
                    kind: DigitalVariableKind::Reg,
                    signedness: Signedness::Unsigned,
                    range: Some(digital_routines::fixed_range(31, start)),
                    items,
                    span: start.extend(self.previous_span()),
                });
            }
            _ if self.sv_word("const") => {
                let variable = self.parse_const_variable(Some(module), None)?;
                module.digital_variables.push(variable);
            }
            _ if self.packed_variable_declaration() => {
                let variable = self.parse_digital_variable_decl(Some(module))?;
                module.digital_variables.push(variable);
            }
            TokenKind::Real | TokenKind::Integer | TokenKind::String => {
                let mut var = self.parse_variable_decl()?;
                var.attributes = attributes.clone();
                module.variables.push(var);
            }
            TokenKind::Electrical | TokenKind::Voltage | TokenKind::Current => {
                let net = self.parse_net_decl()?;
                module.nets.push(net);
            }
            // The discrete half of Verilog-AMS. These keywords were refused by
            // name until the digital grammar existed; each one that gained a
            // production moved here.
            TokenKind::Wire | TokenKind::Wreal => {
                let net = self.parse_digital_net_decl(module)?;
                module.digital_nets.push(net);
            }
            TokenKind::Assign => {
                let assignments = self.parse_continuous_assign()?;
                module.continuous_assigns.extend(assignments);
            }
            TokenKind::Always | TokenKind::SvReserved => {
                let kind = match (self.current().kind, self.current().text.as_deref()) {
                    (TokenKind::Always, _) => DigitalProcessKind::Always,
                    (_, Some("always_ff")) => DigitalProcessKind::AlwaysFf,
                    (_, Some("always_comb")) => DigitalProcessKind::AlwaysComb,
                    (_, Some("always_latch")) => DigitalProcessKind::AlwaysLatch,
                    (_, Some("final")) => DigitalProcessKind::Final,
                    _ => return Err(self.unsupported_current("module item")),
                };
                let process = self.parse_digital_process(kind)?;
                self.parameter_scopes.finish(module);
                module.digital_processes.push(process);
            }
            // `analog initial` and `analog final` are consumed by the `analog`
            // arm below, so a bare `initial` here is the 1364 procedural block.
            TokenKind::Initial => {
                let process = self.parse_digital_process(DigitalProcessKind::Initial)?;
                self.parameter_scopes.finish(module);
                module.digital_processes.push(process);
            }
            // IEEE 1364-2005 section 10: tasks and functions. `analog
            // function` is consumed by the `analog` arm below.
            TokenKind::Task | TokenKind::Function => {
                let routine = self.parse_digital_routine()?;
                self.parameter_scopes.finish(module);
                module.digital_routines.push(routine);
            }
            TokenKind::AmsDigital if self.digital_keyword_is("realtime") => {
                let var = self.parse_variable_decl()?;
                module.variables.push(var);
            }
            TokenKind::AmsDigital if self.digital_keyword_is("defparam") => {
                self.parse_defparam(module)?;
            }
            // IEEE 1364-2005 section 4.6.3.
            TokenKind::AmsDigital if self.digital_keyword_is("trireg") => {
                let net = self.parse_digital_net_decl(module)?;
                module.digital_nets.push(net);
            }
            TokenKind::AmsDigital
                if self.digital_keyword_is("time") || self.digital_keyword_is("event") =>
            {
                let time = self.digital_keyword_is("time");
                let variable = self.parse_keyword_variable_decl()?;
                // IEEE 1364-2005 section 12.3.3: a port that a `time` (or
                // `integer`) declaration types is declared without a range.
                if time
                    && let Some(item) = variable.items.iter().find(|item| {
                        module
                            .port_declarations
                            .iter()
                            .any(|port| port.range.is_some() && port.names.contains(&item.name))
                    })
                {
                    return Err(ParseError::new(
                        ParseErrorKind::Expected {
                            expected: format!(
                                "a port `{}` declared without a range, as a `time` declaration \
                                 of it requires (IEEE 1364-2005 section 12.3.3)",
                                item.name
                            ),
                            found: "a ranged port declaration".to_string(),
                        },
                        item.span,
                    ));
                }
                module.digital_variables.push(variable);
            }
            // An escaped name starts an instance of a module declared with
            // one (`\a.u  m();`, IEEE 1364-2005 section 3.7.1).
            TokenKind::Identifier | TokenKind::EscapedIdentifier => {
                self.parse_identifier_module_item(module)?;
            }
            TokenKind::Ground => {
                let net = self.parse_ground_decl()?;
                module.nets.push(net);
            }
            TokenKind::Analog => {
                let next_kind = self.tokens.get(self.pos + 1).map(|t| t.kind);
                match next_kind {
                    Some(TokenKind::Function) => {
                        let func = self.parse_analog_function()?;
                        module.functions.push(func);
                    }
                    Some(TokenKind::Initial) => {
                        self.advance(); // consume 'analog'
                        self.advance(); // consume 'initial'
                        let block = self.parse_analog_statement_as_block()?;
                        Self::merge_analog_block(&mut module.analog_initial, block);
                    }
                    Some(TokenKind::Final) => {
                        self.advance(); // consume 'analog'
                        self.advance(); // consume 'final'
                        let block = self.parse_analog_statement_as_block()?;
                        Self::merge_analog_block(&mut module.analog_final, block);
                    }
                    _ => {
                        let block = self.parse_analog_block()?;
                        Self::merge_analog_block(&mut module.analog_block, block);
                    }
                }
            }
            // IEEE 1364-2005 section 12.4. The region is read here and unrolled
            // at `endmodule`, so no later pass sees one.
            TokenKind::Genvar => {
                let declaration = self.parse_genvar_decl()?;
                module.genvars.push(declaration);
            }
            TokenKind::Generate => {
                self.parse_generate_region(module)?;
            }
            // IEEE 1364-2005 §12.4 makes the enclosing region optional.
            TokenKind::For | TokenKind::If | TokenKind::Case => {
                module.generates.push(self.parse_generate_construct()?);
            }
            // IEEE 1364-2005 section 14.
            TokenKind::Specify => {
                self.parse_specify_block(module)?;
            }
            // An `endgenerate` with no region open. Refused by name rather than
            // as an unrecognized module item, which would blame the keyword
            // without saying what is missing.
            TokenKind::Endgenerate => {
                return Err(self.unsupported_generate());
            }
            // The digital half of Verilog-AMS. `analog initial` and
            // `analog final` are handled by the `analog` arm above, so a bare
            // `initial` reaching here is the 1364 procedural block.
            kind if Self::is_digital_construct_keyword(kind) => {
                return Err(self.unsupported_ams_construct());
            }
            _ => {
                return Err(self.unsupported_current("module item"));
            }
        }
        if !attributes.is_empty() {
            for net in &mut module.nets[nets_before..] {
                net.attributes.splice(0..0, attributes.iter().cloned());
            }
        }
        Ok(())
    }

    /// A module declared inside another: SystemVerilog nests modules (IEEE
    /// 1800 section 23.4), Verilog and Verilog-AMS do not. The inner module
    /// is read to its `endmodule` and set aside, so the outer module's own
    /// items after it are read as its items, not as stray text.
    fn refuse_nested_module(&mut self, module: &Module) -> Result<(), ParseError> {
        let span = self.current_span();
        self.advance();
        let inner = self.current().text.clone().unwrap_or_default();
        let mut depth = 1_usize;
        while !self.at_end() && depth > 0 {
            match self.current().kind {
                TokenKind::Module | TokenKind::Macromodule => depth += 1,
                TokenKind::Endmodule => depth -= 1,
                _ => {}
            }
            self.advance();
        }
        self.recovered.push(ParseError::new(
            ParseErrorKind::UnsupportedConstruct {
                context: "module item".into(),
                found: format!(
                    "module '{inner}' is declared inside module '{}'; declare it at file level, \
                     after the endmodule of '{}', and instantiate it there",
                    module.name, module.name
                ),
            },
            span,
        ));
        Ok(())
    }

    /// Merge an analog block into an optional slot (the LRM allows multiple
    /// analog blocks; they execute in declaration order).
    fn merge_analog_block(slot: &mut Option<AnalogBlock>, block: AnalogBlock) {
        match slot {
            Some(existing) => {
                existing.span = existing.span.extend(block.span);
                existing.statements.extend(block.statements);
            }
            None => *slot = Some(block),
        }
    }

    /// Parse a single analog statement and wrap it in a block
    fn parse_analog_statement_as_block(&mut self) -> Result<AnalogBlock, ParseError> {
        let start = self.current_span();
        let stmt = self.parse_analog_statement()?;
        let statements = Self::flatten_block_statement(stmt);
        Ok(AnalogBlock {
            statements,
            span: start.extend(self.previous_span()),
        })
    }

    /// Parse a module item that starts with a plain identifier.
    ///
    /// Distinguishes user-defined discipline net declarations
    /// (`thermal t1, t2;`) and named branch declarations
    /// (`branch (a, b) br;`) from other constructs.
    fn parse_identifier_module_item(&mut self, module: &mut Module) -> Result<(), ParseError> {
        let first_text = self.current().text.clone().unwrap_or_default();

        // The Verilog-AMS words are names in SystemVerilog, so an analog
        // block or a branch reaches here as an identifier. Refused by what it
        // is rather than as a malformed declaration.
        if module.language == SourceLanguage::SystemVerilog
            && (matches!(first_text.as_str(), "analog" | "ground")
                || (first_text == "branch" && self.peek_is(TokenKind::LParen)))
        {
            return Err(self.error(ParseErrorKind::SvAnalog {
                module: module.name.to_string(),
            }));
        }

        // Named branch declaration: branch (a [, b]) name1, name2 ;
        if first_text == "branch" && self.peek_is(TokenKind::LParen) {
            let branches = self.parse_branch_decl()?;
            module.branches.extend(branches);
            return Ok(());
        }

        if self.peek_is(TokenKind::LBracket) {
            module.nets.push(self.parse_net_decl()?);
            return Ok(());
        }

        // A discipline followed by attributes, Cadence's spelling of a net
        // with inherited-connection properties: `logic (* … *) d;`. An
        // instance's parentheses never open with `*`.
        if self.peek_is(TokenKind::LParen)
            && self.tokens.get(self.pos + 2).map(|token| token.kind) == Some(TokenKind::Star)
        {
            module.nets.push(self.parse_net_decl()?);
            return Ok(());
        }

        // Net declaration with a user-defined discipline: `ident ident [, ident]* ;`
        // An instance declaration would have parentheses before the semicolon.
        if self.peek_is(TokenKind::Identifier) || self.peek_is(TokenKind::EscapedIdentifier) {
            let mut lookahead = self.pos + 1;
            let mut is_net_decl = false;
            while let Some(tok) = self.tokens.get(lookahead) {
                match tok.kind {
                    TokenKind::Identifier | TokenKind::EscapedIdentifier => lookahead += 1,
                    TokenKind::Comma => lookahead += 1,
                    TokenKind::Semicolon => {
                        is_net_decl = true;
                        break;
                    }
                    _ => break,
                }
            }
            if is_net_decl {
                let net = self.parse_net_decl()?;
                module.nets.push(net);
                return Ok(());
            }
        }

        // A gate primitive instantiation. Checked before the module-instance
        // branch because the two have the same shape and only the name tells
        // them apart: `nand g10 (N10, N1, N3);` reads exactly like an instance
        // of a module called `nand`, and IEEE 1364-2005 annex B reserves the
        // word so no such module can exist.
        if let Some(gate) = digital::GatePrimitive::from_name(&first_text) {
            return self.parse_gate_instantiation(gate, module);
        }

        if self.peek_is(TokenKind::LParen) && self.contribution_follows() {
            return Err(self.error(ParseErrorKind::Misplaced(
                "a contribution (<+) belongs in an analog block: write `analog` before it, \
                 or put it inside `analog begin` ... `end`"
                    .into(),
            )));
        }

        // Module instance declaration:
        // `model [#(...)] instance (...)[, instance (...)];`
        // The parameter override belongs to every instance in the declaration.
        // A `(` straight after the name opens an unnamed instance, which only
        // a primitive may be (section 8.6); see `udp::expand_instances`.
        if self.peek_is(TokenKind::Identifier)
            || self.peek_is(TokenKind::EscapedIdentifier)
            || self.peek_is(TokenKind::Hash)
            || (self.peek_is(TokenKind::LParen) && !first_text.starts_with("__rspice_"))
        {
            let instances = self.parse_module_instances()?;
            module.instances.extend(instances);
            return Ok(());
        }

        Err(self.unsupported_current("module item"))
    }

    fn parse_module_instances(&mut self) -> Result<Vec<ModuleInstance>, ParseError> {
        let declaration_start = self.current_span();
        let module: SmolStr = self.expect_identifier("instantiated module name")?.into();
        if self.check(TokenKind::LParen) && self.strength_specification_follows() {
            return Err(ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: format!("instance of `{module}`"),
                    found: "a drive strength on a primitive instance (IEEE 1364-2005 section \
                            8.6)"
                        .to_string(),
                },
                self.current_span(),
            ));
        }
        let parameters = if self.match_token(TokenKind::Hash) {
            if self.check(TokenKind::LParen) {
                self.parse_instance_parameter_overrides()?
            } else {
                // `#5`: a primitive instance's delay (section 8.6), as one
                // ordered value.
                let start = self.current_span();
                let value = self.parse_delay_value()?;
                vec![ParameterOverride {
                    data_type: None,
                    name: None,
                    value,
                    span: start.extend(self.previous_span()),
                }]
            }
        } else {
            Vec::new()
        };
        let mut instances = Vec::new();
        loop {
            let instance_start = self.current_span();
            let name: SmolStr = if self.check(TokenKind::LParen) {
                SmolStr::default()
            } else {
                self.expect_identifier("module instance name")?.into()
            };
            // IEEE 1364-2005 section 12.1.2 lets a range after the instance
            // name declare an array of instances; generate expansion makes
            // one instance per element once the bounds are constant.
            let array = if self.match_token(TokenKind::LBracket) {
                let left = self.parse_expression()?;
                self.expect(TokenKind::Colon)?;
                let right = self.parse_expression()?;
                self.expect(TokenKind::RBracket)?;
                Some(crate::ast::InstanceArray::Range {
                    left: Box::new(left),
                    right: Box::new(right),
                })
            } else {
                None
            };
            let connections = self.parse_instance_connections()?;
            instances.push(ModuleInstance {
                type_arguments: Vec::new(),
                module: module.clone(),
                name,
                connections,
                parameters: parameters.clone(),
                span: instance_start.extend(self.previous_span()),
                array,
            });
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Semicolon)?;
        let declaration_end = self.previous_span();
        for instance in &mut instances {
            instance.span = declaration_start.extend(declaration_end);
        }
        Ok(instances)
    }

    /// `defparam hierarchical_parameter_identifier = constant_expression
    /// {, ...};` (IEEE 1364-2005 section 12.2.1).
    ///
    /// Resolve generate scopes and indices after parameters and genvars
    /// have values, checking an assignment's enclosing block there too.
    fn parse_defparam(&mut self, module: &mut Module) -> Result<(), ParseError> {
        self.advance();
        loop {
            let start = self.current_span();
            let mut path = Vec::new();
            let mut indices = Vec::new();
            loop {
                let span = self.current_span();
                let name = self.expect_identifier("defparam target")?;
                path.push((SmolStr::from(name), span));
                if self.match_token(TokenKind::LBracket) {
                    indices.push((path.len() - 1, self.parse_expression()?));
                    self.expect(TokenKind::RBracket)?;
                }
                if !self.match_token(TokenKind::Dot) {
                    break;
                }
            }
            self.expect(TokenKind::Assign_)?;
            let value = self.parse_expression()?;
            module.defparams.push(DefparamAssignment {
                path,
                indices,
                origin: None,
                value,
                span: start.extend(self.previous_span()),
            });
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(())
    }

    fn parse_instance_parameter_overrides(&mut self) -> Result<Vec<ParameterOverride>, ParseError> {
        self.expect(TokenKind::LParen)?;
        let mut parameters = Vec::new();
        if !self.check(TokenKind::RParen) {
            let named = self.check(TokenKind::Dot);
            loop {
                let start = self.current_span();
                let mut data_type = None;
                let (name, value) = if named {
                    self.expect(TokenKind::Dot)?;
                    let name: SmolStr = self.expect_identifier("parameter override name")?.into();
                    self.expect(TokenKind::LParen)?;
                    let value = if self.check(TokenKind::RParen) {
                        Expression::NullArgument(self.current_span())
                    } else {
                        self.parse_override_actual(&mut data_type)?
                    };
                    self.expect(TokenKind::RParen)?;
                    (Some(name), value)
                } else if self.check(TokenKind::Comma) || self.check(TokenKind::RParen) {
                    // Preserve the position of a defaulted argument.
                    (None, Expression::NullArgument(start))
                } else {
                    (None, self.parse_override_actual(&mut data_type)?)
                };
                parameters.push(ParameterOverride {
                    data_type,
                    name,
                    value,
                    span: start.extend(self.previous_span()),
                });
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
                if self.check(TokenKind::Dot) != named {
                    return Err(ParseError::expected(
                        "all parameter overrides in one format",
                        "mixed named and ordered module parameter overrides",
                        self.current_span(),
                    ));
                }
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(parameters)
    }

    fn parse_instance_connections(&mut self) -> Result<Vec<Connection>, ParseError> {
        self.expect(TokenKind::LParen)?;
        let mut connections = Vec::new();
        if !self.check(TokenKind::RParen) {
            self.parse_attributes()?;
            let named = self.check(TokenKind::Dot);
            let sv = self.language == SourceLanguage::SystemVerilog;
            let mut wildcard = false;
            loop {
                let start = self.current_span();
                let connection = if named {
                    self.expect(TokenKind::Dot)?;
                    let (syntax, port, signal) = if sv && self.check(TokenKind::Star) {
                        if wildcard {
                            return Err(
                                self.unsupported_current("duplicate wildcard port connection")
                            );
                        }
                        self.advance();
                        wildcard = true;
                        (NamedPortSyntax::Wildcard, SmolStr::default(), None)
                    } else {
                        let port = self.expect_identifier("module port name")?.into();
                        if sv && matches!(self.current().kind, TokenKind::Comma | TokenKind::RParen)
                        {
                            (NamedPortSyntax::Implicit, port, None)
                        } else {
                            self.expect(TokenKind::LParen)?;
                            let signal = if self.check(TokenKind::RParen) {
                                None
                            } else {
                                Some(self.parse_expression()?)
                            };
                            self.expect(TokenKind::RParen)?;
                            (NamedPortSyntax::Explicit, port, signal)
                        }
                    };
                    Connection::Named {
                        syntax,
                        port,
                        signal,
                        span: start.extend(self.previous_span()),
                    }
                } else {
                    let signal = if self.check(TokenKind::Comma) || self.check(TokenKind::RParen) {
                        None
                    } else {
                        Some(self.parse_expression()?)
                    };
                    Connection::Ordered {
                        signal,
                        span: start.extend(self.previous_span()),
                    }
                };
                connections.push(connection);
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
                self.parse_attributes()?;
                if self.check(TokenKind::Dot) != named {
                    return Err(ParseError::expected(
                        "all ports connected by name or all by order",
                        "mixed named and ordered module port connections",
                        self.current_span(),
                    ));
                }
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(connections)
    }

    /// Parse scalar/vector named branches and aliases for port flows.
    fn parse_branch_decl(&mut self) -> Result<Vec<BranchDecl>, ParseError> {
        let start = self.current_span();
        self.advance();
        self.expect(TokenKind::LParen)?;
        let is_port = self.match_token(TokenKind::Lt);
        let (pos, pos_prefix, pos_select) = if is_port {
            (self.expect_identifier("port")?.into(), Vec::new(), None)
        } else {
            self.parse_branch_terminal()?
        };
        let (neg, neg_prefix, neg_select) = if is_port {
            self.expect(TokenKind::Gt)?;
            (SmolStr::default(), Vec::new(), None)
        } else if self.match_token(TokenKind::Comma) {
            self.parse_branch_terminal()?
        } else {
            (SmolStr::default(), Vec::new(), None)
        };
        self.expect(TokenKind::RParen)?;
        let mut branches = Vec::new();
        loop {
            let name = self.expect_identifier("branch name")?;
            let range = self.parse_optional_vector_range()?;
            branches.push(BranchDecl {
                pos_prefix: pos_prefix.clone(),
                neg_prefix: neg_prefix.clone(),
                name: name.into(),
                pos: pos.clone(),
                neg: neg.clone(),
                pos_select: pos_select.clone(),
                neg_select: neg_select.clone(),
                range,
                is_port,
                span: start.extend(self.previous_span()),
            });
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(branches)
    }

    fn parse_branch_terminal(
        &mut self,
    ) -> Result<(SmolStr, Vec<Expression>, Option<PackedSelect>), ParseError> {
        let name = self.parse_reference_endpoint("branch terminal", false)?;
        let mut prefix = Vec::new();
        let mut select = None;
        while self.match_token(TokenKind::LBracket) {
            if let Some(previous) = select.take() {
                let PackedSelect::Bit(index) = previous else {
                    return Err(self.error(ParseErrorKind::InvalidExpression));
                };
                prefix.push(*index);
            }
            let msb = Box::new(self.parse_expression()?);
            select = Some(if self.match_token(TokenKind::Colon) {
                PackedSelect::Part {
                    msb,
                    lsb: Box::new(self.parse_expression()?),
                }
            } else {
                PackedSelect::Bit(msb)
            });
            self.expect(TokenKind::RBracket)?;
        }
        Ok((name, prefix, select))
    }

    /// Parse port declaration: `input/output/inout [discipline] names;`
    fn parse_port_declaration(
        &mut self,
        module: &mut Module,
    ) -> Result<(PortDeclaration, Vec<Vec<ArrayDimension>>), ParseError> {
        let start = self.current_span();
        let direction = match self.current().kind {
            TokenKind::Input => {
                self.advance();
                PortDirection::Input
            }
            TokenKind::Output => {
                self.advance();
                PortDirection::Output
            }
            TokenKind::Inout => {
                self.advance();
                PortDirection::Inout
            }
            _ => return Err(self.error(ParseErrorKind::InvalidPort)),
        };

        let PortContext {
            discipline,
            signedness,
            range,
            inner,
            net_type,
            nettype,
            ..
        } = self.port_context(module, direction, start)?;
        // Cadence's placement of a port's attributes, after its type.
        let attributes = self.parse_attributes()?;

        // Port names
        let mut names = Vec::new();
        let mut initializers = Vec::new();
        let mut dimensions = Vec::new();
        loop {
            let name: SmolStr = self.expect_identifier("port name")?.into();
            dimensions.push(self.port_dimensions(&name, discipline.is_some(), net_type)?);
            if !inner.is_empty() {
                module.packed_rows.insert(name.clone(), inner.clone());
            }
            initializers.extend(self.parse_port_initializer(direction, net_type, &name, false)?);
            names.push(name);
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }

        self.expect(TokenKind::Semicolon)?;
        Ok((
            PortDeclaration {
                direction,
                discipline,
                range,
                signedness,
                net_type,
                nettype,
                names,
                initializers,
                attributes,
                span: start.extend(self.previous_span()),
            },
            dimensions,
        ))
    }

    fn four_state_atom(token: &Token) -> bool {
        token.kind == TokenKind::Integer
            || token.kind == TokenKind::AmsDigital && token.text.as_deref() == Some("time")
    }

    fn parse_four_state_atom(&mut self) -> Result<(bool, Signedness), ParseError> {
        let integer = self.check(TokenKind::Integer);
        self.advance();
        let signedness = if matches!(self.current().kind, TokenKind::Signed | TokenKind::Unsigned) {
            self.parse_signedness()
        } else if integer {
            Signedness::Signed
        } else {
            Signedness::Unsigned
        };
        if self.check(TokenKind::LBracket) {
            return Err(
                self.unsupported_current("integer and time types have a fixed packed width")
            );
        }
        Ok((integer, signedness))
    }

    fn port_context(
        &mut self,
        module: &Module,
        direction: PortDirection,
        span: Span,
    ) -> Result<PortContext, ParseError> {
        // IEEE 1800-2017 23.2.2.3. An integer or time here specifies the
        // data type. Only an explicit kind or the direction makes it a net
        // or variable. The 1364 output-variable rule remains separate.
        if self.language == SourceLanguage::SystemVerilog
            && (Self::four_state_atom(self.current())
                || ((self.check(TokenKind::Wire) || self.sv_var())
                    && self
                        .tokens
                        .get(self.pos + 1)
                        .is_some_and(Self::four_state_atom)))
        {
            let wire = if self.check(TokenKind::Wire) {
                self.parse_port_storage_type()
            } else {
                None
            };
            let var = self.sv_var();
            if var {
                if direction == PortDirection::Inout {
                    return Err(self.error(ParseErrorKind::InvalidPort));
                }
                self.advance();
            }
            let (integer, signedness) = self.parse_four_state_atom()?;
            let net_type = if let Some(kind) = wire {
                kind
            } else if var || direction == PortDirection::Output {
                if integer && signedness == Signedness::Signed && direction == PortDirection::Output
                {
                    PortNetType::Integer
                } else if !integer
                    && signedness == Signedness::Unsigned
                    && direction == PortDirection::Output
                {
                    PortNetType::Time
                } else {
                    PortNetType::Variable(SvIntegralType::Logic)
                }
            } else {
                PortNetType::Wire(implicit_nets::kind_at(&self.net_defaults, span).ok_or_else(
                    || {
                        self.unsupported_current(
                            "declare the port kind explicitly under `default_nettype none`",
                        )
                    },
                )?)
            };
            return Ok(PortContext {
                direction,
                discipline: None,
                signedness,
                range: (net_type != PortNetType::Integer)
                    .then(|| digital_routines::fixed_range(if integer { 31 } else { 63 }, span)),
                inner: Vec::new(),
                net_type: Some(net_type),
                nettype: None,
            });
        }

        // A named variable's integral type is bound with the other aliases.
        if self.sv_var() {
            let saved = self.pos;
            self.advance();
            if let Some(target) = self.parse_named_net_or_port_type()? {
                if direction == PortDirection::Inout {
                    return Err(self.error(ParseErrorKind::InvalidPort));
                }
                return Ok(PortContext {
                    direction,
                    discipline: None,
                    signedness: Signedness::Unsigned,
                    range: self.parse_optional_vector_range()?,
                    inner: self.parse_inner_packed_range(Some(module))?,
                    net_type: Some(PortNetType::Variable(SvIntegralType::Logic)),
                    nettype: Some(target),
                });
            }
            self.pos = saved;
        }
        let explicit_net = if self.language == SourceLanguage::SystemVerilog
            && self.check(TokenKind::Wire)
        {
            let plain_wire = self.current().text.as_deref() == Some("wire");
            let net = self.parse_port_storage_type();
            if self.check(TokenKind::Real) {
                if !self.icarus_real_wire {
                    return Err(self.invalid_sv_real_net());
                }
                if !plain_wire {
                    return Err(self.unsupported_current("a real net port other than a plain wire"));
                }
                self.advance();
                Some(PortNetType::Wreal(WrealResolution::Single))
            } else {
                net
            }
        } else {
            None
        };
        let nettype = self.parse_named_net_or_port_type()?;
        let (net_type, discipline) = if nettype.is_some() {
            (Some(explicit_net.unwrap_or(PortNetType::Nettype)), None)
        } else {
            self.parse_port_type_and_discipline(direction, explicit_net)?
        };
        let (signedness, range) = self.parse_port_shape(net_type, span)?;
        let inner = self.port_packed_dimensions(module, discipline.is_some(), net_type)?;
        Ok(PortContext {
            direction,
            discipline,
            signedness,
            range,
            inner,
            net_type,
            nettype,
        })
    }

    fn invalid_sv_real_net(&self) -> ParseError {
        ParseError::expected(
            "a four-state integral type on a built-in net in SystemVerilog. Use a nettype for real data (IEEE 1800-2017 §6.7.1)",
            self.current().describe(),
            self.current_span(),
        )
    }

    /// VAMS-2023 6.5.2 puts the discipline before a net/reg type. Preserve the
    /// previously accepted type-before-discipline spelling as a compatibility form.
    fn parse_port_type_and_discipline(
        &mut self,
        direction: PortDirection,
        explicit_net: Option<PortNetType>,
    ) -> Result<(Option<PortNetType>, Option<SmolStr>), ParseError> {
        if self.sv_var() {
            if explicit_net.is_some() || direction == PortDirection::Inout {
                return Err(self.error(ParseErrorKind::InvalidPort));
            }
            let ty = self.take_sv_variable_type().unwrap();
            return Ok((Some(PortNetType::Variable(ty)), None));
        }
        let mut net_type = explicit_net.or_else(|| self.parse_port_storage_type());
        if let Some(ty) = self.sv_integral().filter(|ty| ty.is_two_state()) {
            // Ordinary resolved nets need a four-state data type. As in
            // slang, accept a typed two-state input as a variable when
            // there is no explicit net kind.
            if net_type.is_some() || direction == PortDirection::Inout {
                return Err(ParseError::expected(
                    format!("a variable port for the two-state type `{}`", ty.keyword()),
                    self.current().describe(),
                    self.current_span(),
                ));
            }
            self.advance();
            return Ok((Some(PortNetType::Variable(ty)), None));
        }
        if self.sv_logic() {
            // IEEE 1800-2017 23.2.2.3. With an explicit data type an
            // output defaults to a variable. Inputs and inouts retain
            // their ordinary implicit net kind. An explicit wire wins.
            let storage = match net_type {
                Some(PortNetType::Wire(_)) => net_type,
                None if direction == PortDirection::Output => {
                    Some(PortNetType::Variable(SvIntegralType::Logic))
                }
                None => None,
                _ => return Err(self.error(ParseErrorKind::InvalidPort)),
            };
            self.advance();
            return Ok((storage, None));
        }
        let discipline = if self.is_discipline_keyword()
            || (matches!(
                self.current().kind,
                TokenKind::Identifier | TokenKind::EscapedIdentifier
            ) && self.current().text.as_deref() != Some("signed")
                && (matches!(
                    self.tokens.get(self.pos + 1).map(|token| token.kind),
                    Some(
                        TokenKind::Identifier
                            | TokenKind::EscapedIdentifier
                            | TokenKind::LBracket
                            | TokenKind::Wire
                            | TokenKind::Reg
                            | TokenKind::Wreal
                            | TokenKind::Integer
                            | TokenKind::Real
                            | TokenKind::Signed
                            | TokenKind::Unsigned
                    )
                ) || (self.tokens.get(self.pos + 1).map(|token| token.kind)
                    == Some(TokenKind::LParen)
                    && self.tokens.get(self.pos + 2).map(|token| token.kind)
                        == Some(TokenKind::Star)))
                && !self.names_unpacked_port())
        {
            Some(self.expect_identifier("discipline")?.into())
        } else {
            None
        };
        if net_type.is_none() && discipline.is_some() {
            net_type = self.parse_port_storage_type();
        }
        if matches!(net_type, Some(PortNetType::Integer | PortNetType::Time))
            && discipline.is_some()
        {
            return Err(self.error(ParseErrorKind::InvalidPort));
        }
        self.check_integer_port(direction, net_type)?;
        Ok((net_type, discipline))
    }

    /// A port's signedness and range. `integer` and `time` fix both and take
    /// neither (IEEE 1364-2005 section 4.8): a signed 32-bit and an unsigned
    /// 64-bit variable.
    fn parse_port_shape(
        &mut self,
        net_type: Option<PortNetType>,
        span: Span,
    ) -> Result<(Signedness, Option<VectorRange>), ParseError> {
        Ok(match net_type {
            Some(PortNetType::Variable(ty)) => self.sv_integral_shape(ty, span)?,
            Some(PortNetType::Real)
                if matches!(self.current().kind, TokenKind::Signed | TokenKind::Unsigned) =>
            {
                return Err(self.error(ParseErrorKind::UnexpectedToken(
                    "a real output cannot have a signing qualifier".into(),
                )));
            }
            Some(PortNetType::Integer) => (Signedness::Signed, self.parse_optional_vector_range()?),
            Some(PortNetType::Time) => (
                Signedness::Unsigned,
                Some(digital_routines::time_range(span)),
            ),
            _ => (self.parse_signedness(), self.parse_optional_vector_range()?),
        })
    }

    fn parse_port_storage_type(&mut self) -> Option<PortNetType> {
        let result = match self.current().kind {
            TokenKind::Wire => PortNetType::Wire(
                self.current()
                    .text
                    .as_deref()
                    .and_then(DigitalNetKind::from_keyword)
                    .unwrap_or(DigitalNetKind::Wire),
            ),
            TokenKind::Reg => PortNetType::Reg,
            TokenKind::Integer => PortNetType::Integer,
            TokenKind::AmsDigital if self.digital_keyword_is("time") => PortNetType::Time,
            TokenKind::Wreal => PortNetType::Wreal(self.wreal_resolution()),
            // Existing RSpice compatibility extension; the standard's
            // output_variable_type is integer or time, and real ports are wreal.
            TokenKind::Real => PortNetType::Real,
            _ => return None,
        };
        self.advance();
        Some(result)
    }

    /// The integer and time output-variable forms have no discipline, sign or
    /// range prefix, and only an output port may be a variable (IEEE
    /// 1364-2005 section 12.3.3).
    fn check_integer_port(
        &self,
        direction: PortDirection,
        net_type: Option<PortNetType>,
    ) -> Result<(), ParseError> {
        if matches!(net_type, Some(PortNetType::Integer | PortNetType::Time))
            && (direction != PortDirection::Output
                || !self.check(TokenKind::Identifier)
                || self.peek_is(TokenKind::Identifier))
        {
            return Err(self.error(ParseErrorKind::InvalidPort));
        }
        Ok(())
    }

    /// Whether the identifier at the cursor is a port name followed by unpacked
    /// dimensions (`input wire a [0:1])`) rather than a discipline followed by
    /// a packed range (`input electrical [3:0] bus`). A discipline's range
    /// leads to the port name; a port's dimensions end the port.
    fn names_unpacked_port(&self) -> bool {
        let mut at = self.pos + 1;
        while self.tokens.get(at).map(|token| token.kind) == Some(TokenKind::LBracket) {
            let mut depth = 0_usize;
            loop {
                match self.tokens.get(at).map(|token| token.kind) {
                    Some(TokenKind::LBracket) => depth += 1,
                    Some(TokenKind::RBracket) => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    Some(_) => {}
                    None => return false,
                }
                at += 1;
            }
            at += 1;
        }
        at > self.pos + 1
            && !matches!(
                self.tokens.get(at).map(|token| token.kind),
                Some(TokenKind::Identifier | TokenKind::EscapedIdentifier)
            )
    }

    fn port_packed_dimensions(
        &mut self,
        module: &Module,
        disciplined: bool,
        ty: Option<PortNetType>,
    ) -> Result<Vec<VectorRange>, ParseError> {
        if self.language != SourceLanguage::SystemVerilog || !self.check(TokenKind::LBracket) {
            return Ok(Vec::new());
        }
        if disciplined
            || matches!(
                ty,
                Some(
                    PortNetType::Real
                        | PortNetType::Wreal(_)
                        | PortNetType::Integer
                        | PortNetType::Time
                )
            )
        {
            return Err(self.error(ParseErrorKind::SvRefused(
                "packed port dimensions require an integral vector type".into(),
            )));
        }
        self.parse_inner_packed_range(Some(module))
    }

    /// Unpacked dimensions belong to the individual declared name. Only
    /// the packed element type carries over to the next ANSI declarator.
    fn port_dimensions(
        &mut self,
        name: &str,
        disciplined: bool,
        ty: Option<PortNetType>,
    ) -> Result<Vec<ArrayDimension>, ParseError> {
        if !self.check(TokenKind::LBracket) {
            return Ok(Vec::new());
        }
        if self.language != SourceLanguage::SystemVerilog {
            return Err(self.error(ParseErrorKind::UnpackedPortArray {
                name: name.to_owned(),
            }));
        }
        if disciplined
            || matches!(ty, Some(PortNetType::Real | PortNetType::Wreal(_)))
            || self.peek_is(TokenKind::RBracket)
        {
            return Err(self.error(ParseErrorKind::SvRefused(format!(
                "array port `{name}` requires fixed dimensions and an integral element type"
            ))));
        }
        self.parse_unpacked_dimensions()
    }

    fn parse_port_initializer(
        &mut self,
        direction: PortDirection,
        net_type: Option<PortNetType>,
        name: &SmolStr,
        ansi_digital: bool,
    ) -> Result<Vec<(SmolStr, Expression)>, ParseError> {
        if !self.check(TokenKind::Assign_) {
            return Ok(Vec::new());
        }
        let input_default = direction == PortDirection::Input
            && ansi_digital
            && self.language == SourceLanguage::SystemVerilog
            && !matches!(net_type, Some(PortNetType::Wreal(_)));
        let variable_initial = direction == PortDirection::Output
            && matches!(
                net_type,
                Some(
                    PortNetType::Reg
                        | PortNetType::Variable(_)
                        | PortNetType::Integer
                        | PortNetType::Time
                        | PortNetType::Real
                        // A type name is resolved to a variable or nettype
                        // when packages and type arguments are bound.
                        | PortNetType::Nettype
                )
            );
        if !input_default && !variable_initial {
            return Err(self.error(ParseErrorKind::InvalidPort));
        }
        self.advance();
        Ok(vec![(name.clone(), self.parse_expression()?)])
    }

    /// The separate declaration a section 12.3.4 compact port stands for.
    ///
    /// `output reg [3:0] q;` and `output [3:0] q; reg [3:0] q;` are the same
    /// declaration written two ways, so the compact form is expanded here into
    /// the pair the rest of the compiler already understands rather than being
    /// given a second representation everything downstream would have to know
    /// about.
    fn expand_port_net_type(
        module: &mut Module,
        declaration: &mut PortDeclaration,
        dimensions: impl IntoIterator<Item = Vec<ArrayDimension>> + AsRef<[Vec<ArrayDimension>]>,
    ) {
        let input = declaration.direction == PortDirection::Input;
        if (input && !declaration.initializers.is_empty())
            || dimensions.as_ref().iter().any(|d| !d.is_empty())
            || declaration
                .names
                .first()
                .is_some_and(|name| module.packed_rows.contains_key(name))
        {
            // An implicit net normally needs no declaration. Retain its
            // dimensions on the same digital item as for an explicit wire.
            declaration
                .net_type
                .get_or_insert(PortNetType::Wire(DigitalNetKind::Wire));
            if declaration.net_type == Some(PortNetType::Integer) && declaration.range.is_none() {
                declaration.net_type = Some(PortNetType::Variable(SvIntegralType::Logic));
                declaration.range = Some(digital_routines::fixed_range(31, declaration.span));
            }
        }
        let Some(net_type) = declaration.net_type else {
            return;
        };
        let items: Vec<DigitalDeclItem> = declaration
            .names
            .iter()
            .zip(dimensions)
            .map(|(name, dimensions)| DigitalDeclItem {
                name: name.clone(),
                dimensions,
                // A default drives only an omitted input at instantiation.
                // It must not introduce a competing declaration assignment.
                init: if input {
                    None
                } else {
                    declaration
                        .initializers
                        .iter()
                        .find(|(port, _)| port == name)
                        .map(|(_, expression)| expression.clone())
                },
                span: declaration.span,
            })
            .collect();
        // Named variable types use the same deferred declaration as a
        // bare type name. The port retains its explicit variable kind.
        let net_type =
            if declaration.nettype.is_some() && matches!(net_type, PortNetType::Variable(_)) {
                PortNetType::Nettype
            } else {
                net_type
            };
        match net_type {
            PortNetType::Wire(kind) => module.digital_nets.push(DigitalNetDecl {
                nettype: declaration.nettype.clone(),
                kind,
                signedness: declaration.signedness,
                range: declaration.range.clone(),
                items,
                span: declaration.span,
            }),
            // `input wreal in;` stands for `input in; wreal in;` the same way
            // `output reg q;` stands for its pair, so it expands into the
            // declaration the rest of the compiler already reads.
            // `input rnet x;` stands for `input x; rnet x;` in the same way.
            PortNetType::Nettype => module.digital_nets.push(DigitalNetDecl {
                nettype: declaration.nettype.clone(),
                kind: DigitalNetKind::UNBOUND_NETTYPE,
                signedness: Signedness::Unsigned,
                range: declaration.range.clone(),
                items,
                span: declaration.span,
            }),
            PortNetType::Wreal(resolution) => module.digital_nets.push(DigitalNetDecl {
                nettype: None,
                kind: DigitalNetKind::Wreal(resolution),
                signedness: Signedness::Unsigned,
                range: declaration.range.clone(),
                items,
                span: declaration.span,
            }),
            // Compact outputs use the same numeric ownership pass as an
            // output completed by a separate real or integer declaration.
            // A declaration initializer does not select a simulation domain.
            PortNetType::Integer | PortNetType::Real => module.variables.push(VariableDecl {
                var_type: if net_type == PortNetType::Real {
                    VarType::Real
                } else {
                    VarType::Integer
                },
                items: items
                    .into_iter()
                    .map(|item| VariableItem {
                        name: item.name,
                        dimensions: item.dimensions,
                        init: item.init,
                        span: item.span,
                    })
                    .collect(),
                attributes: Vec::new(),
                span: declaration.span,
            }),
            // `time` is the unsigned 64-bit reg a module-level `time` declares;
            // the port's shape already says so.
            PortNetType::Reg | PortNetType::Time | PortNetType::Variable(_) => {
                module.digital_variables.push(DigitalVariableDecl {
                    local_packed: None,
                    const_lifetime: None,
                    kind: match declaration.net_type {
                        Some(PortNetType::Variable(ty)) => DigitalVariableKind::Integral(ty),
                        _ => DigitalVariableKind::Reg,
                    },
                    signedness: declaration.signedness,
                    range: declaration.range.clone(),
                    items,
                    span: declaration.span,
                })
            }
        }
    }

    /// Parse a parameter declaration (one or more comma-separated assignments)
    /// `module_parameter_port_list ::= # ( parameter_declaration { ,
    /// parameter_declaration } )` (IEEE 1364-2005 A.1.3). Each declaration
    /// opens with `parameter` and gives every name its value. SystemVerilog
    /// also permits localparam declarations and parameter ports requiring
    /// an explicit value at each instance (IEEE 1800 6.20).
    fn parse_parameter_port_list(&mut self, module: &mut Module) -> Result<(), ParseError> {
        self.expect(TokenKind::Hash)?;
        self.expect(TokenKind::LParen)?;
        let sv = module.language == SourceLanguage::SystemVerilog;
        if sv && self.match_token(TokenKind::RParen) {
            return Ok(());
        }
        let mut local = false;
        loop {
            let attributes = self.parse_attributes()?;
            if self.check(TokenKind::Parameter) {
                local = false;
            } else if sv && self.check(TokenKind::Localparam) {
                local = true;
            } else if !sv {
                return Err(ParseError::expected(
                    "`parameter`, which opens each declaration of a module parameter port list \
                     (IEEE 1364-2005 A.1.3)"
                        .to_string(),
                    self.current().describe(),
                    self.current_span(),
                ));
            }
            if sv && self.type_parameter_follows() {
                self.parse_type_parameters(module, local, true)?;
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
                continue;
            }
            let declarations = self.parse_parameter_items(&attributes, true, Some(module))?;
            if (!sv || local)
                && let Some(declaration) = declarations
                    .iter()
                    .find(|declaration| declaration.default.is_none())
            {
                return Err(ParseError::expected(
                    format!("a value for parameter `{}`", declaration.name),
                    "none".to_string(),
                    declaration.span,
                ));
            }
            // Only overridable parameters consume ordered instance slots.
            if local {
                module.localparams.extend(declarations);
            } else {
                module.parameters.extend(declarations);
            }
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(())
    }

    fn parse_parameter(
        &mut self,
        attributes: &[Attribute],
    ) -> Result<Vec<ParameterDecl>, ParseError> {
        self.parse_parameter_items(attributes, false, None)
    }

    /// One `parameter` or `localparam` declaration. In a parameter port list
    /// it ends before the next declaration or at the closing parenthesis.
    /// In a module body it ends at its semicolon.
    fn parse_parameter_items(
        &mut self,
        attributes: &[Attribute],
        in_port_list: bool,
        module: Option<&mut Module>,
    ) -> Result<Vec<ParameterDecl>, ParseError> {
        let start = self.current_span();
        if !in_port_list
            || matches!(
                self.current().kind,
                TokenKind::Parameter | TokenKind::Localparam
            )
        {
            self.advance();
        }

        let sv = self.language == SourceLanguage::SystemVerilog;
        let sv_type = if sv && self.named_port_type_follows() {
            Some(Box::new(self.parse_type_ref()?))
        } else {
            None
        };
        let sv_integral = self
            .sv_integral()
            .or_else(|| (sv && self.check(TokenKind::Reg)).then_some(SvIntegralType::Logic));
        let packed = if let Some(ty) = sv_integral {
            let span = self.current_span();
            self.advance();
            let (sign, range) = self.sv_integral_shape(ty, span)?;
            // An explicit vector type without dimensions is one bit.
            Some((
                sign,
                range.unwrap_or_else(|| digital_routines::fixed_range(0, span)),
            ))
        } else if sv
            && (self.check(TokenKind::Integer) || self.digital_keyword_is("time"))
            && (self.peek_is(TokenKind::Signed) || self.peek_is(TokenKind::Unsigned))
        {
            let span = self.current_span();
            let high = if self.check(TokenKind::Integer) {
                31
            } else {
                63
            };
            self.advance();
            Some((
                self.parse_signedness(),
                digital_routines::fixed_range(high, span),
            ))
        } else {
            None
        };

        // IEEE 1364 time and realtime have the same representations as
        // unsigned [63:0] and real, including assignment conversion.
        let time_range = if packed.is_none() && self.digital_keyword_is("time") {
            let span = self.current_span();
            self.advance();
            Some(digital_routines::time_range(span))
        } else {
            None
        };
        let (param_type, type_is_explicit) = if time_range.is_some() || packed.is_some() {
            (ParamType::Real, false)
        } else if self.check(TokenKind::Real) || self.digital_keyword_is("realtime") {
            self.advance();
            (ParamType::Real, true)
        } else if self.match_token(TokenKind::Integer) {
            (ParamType::Integer, true)
        } else if self.match_token(TokenKind::String) {
            (ParamType::String, true)
        } else {
            // Retain the historical analog placeholder; digital lowering
            // infers an untyped parameter from its assigned expression.
            (ParamType::Real, false)
        };

        let signedness = if let Some((sign, _)) = &packed {
            Some(*sign)
        } else if time_range.is_some() {
            Some(Signedness::Unsigned)
        } else if !type_is_explicit
            && (self.check(TokenKind::Signed) || (sv && self.check(TokenKind::Unsigned)))
        {
            let before = self.pos;
            let signing = self.parse_signedness();
            (self.pos != before).then_some(signing)
        } else {
            None
        };
        let vector_type = !type_is_explicit
            && time_range.is_none()
            && sv_integral.map_or(packed.is_none(), |ty| ty.atom_width().is_none());
        let packed_range = if let Some((_, range)) = packed {
            Some(range)
        } else if type_is_explicit || time_range.is_some() {
            time_range
        } else {
            self.parse_optional_vector_range()?
        };

        // Pull desc/units out of any preceding attribute instance
        let inner =
            if sv && vector_type && packed_range.is_some() && self.check(TokenKind::LBracket) {
                self.parse_inner_packed_range(module.as_deref())?
            } else {
                Vec::new()
            };
        let (description, units) = Self::extract_param_attributes(attributes);

        let mut decls = Vec::new();
        loop {
            let item_start = if decls.is_empty() {
                start
            } else {
                self.current_span()
            };
            let name = self.expect_identifier("parameter name")?;
            let dimensions = self.parse_unpacked_dimensions()?;
            if dimensions.iter().any(|dimension| dimension.by_size)
                && !(sv_type.is_some()
                    || packed_range.is_some()
                    || param_type == ParamType::Integer)
            {
                return Err(ParseError::new(
                    ParseErrorKind::SvRefused(
                        "size-only parameter dimensions require an integral element type".into(),
                    ),
                    item_start,
                ));
            }

            // Optional default value, a constant mintypmax expression (IEEE
            // 1364-2005 A.2.4).
            let default = if self.match_token(TokenKind::Assign_) {
                Some(
                    self.parse_mintypmax_expression()?
                        .into_unpacked_array_value(dimensions.len()),
                )
            } else {
                None
            };

            if !in_port_list && self.language != SourceLanguage::VerilogAms && default.is_none() {
                return Err(ParseError::expected(
                    format!("a value for parameter `{name}` outside the parameter port list"),
                    self.current().describe(),
                    item_start,
                ));
            }

            // Range constraints: any sequence of `from <bound>` and
            // `exclude <value>` clauses
            let mut bounds = Vec::new();
            let mut exclude = Vec::new();
            let mut string_sets = Vec::new();
            let range_start = self.current_span();
            loop {
                if self.match_token(TokenKind::From) {
                    if self.at_string_value_set() {
                        string_sets.push(self.parse_string_value_set(false)?);
                    } else {
                        bounds.push(self.parse_range_bound(false)?);
                    }
                } else if self.match_token(TokenKind::Exclude) {
                    if self.at_string_value_set() {
                        string_sets.push(self.parse_string_value_set(true)?);
                    } else if self.at_excluded_interval() {
                        bounds.push(self.parse_range_bound(true)?);
                    } else {
                        exclude.push(self.parse_expression()?);
                    }
                } else {
                    break;
                }
            }

            let range = if bounds.is_empty() && exclude.is_empty() && string_sets.is_empty() {
                None
            } else {
                Some(ParameterRange {
                    bounds,
                    exclude,
                    string_sets,
                    span: range_start.extend(self.previous_span()),
                })
            };

            decls.push(ParameterDecl {
                is_given: false,
                param_type,
                type_is_explicit,
                sv_type: sv_type.clone(),
                sv_integral,
                signedness,
                packed_range: packed_range.clone(),
                name: self
                    .parameter_scopes
                    .declare_parameter(name.into(), item_start)?,
                dimensions,
                default,
                range,
                units: units.clone(),
                description: description.clone(),
                attributes: attributes.to_vec(),
                span: item_start.extend(self.previous_span()),
            });

            if in_port_list
                && self.check(TokenKind::Comma)
                && (self.peek_is(TokenKind::Parameter)
                    || (sv
                        && self.tokens.get(self.pos + 1).is_some_and(|token| {
                            matches!(
                                token.kind,
                                TokenKind::Localparam
                                    | TokenKind::Integer
                                    | TokenKind::Reg
                                    | TokenKind::Real
                                    | TokenKind::String
                                    | TokenKind::Signed
                                    | TokenKind::Unsigned
                                    | TokenKind::LBracket
                            ) || Self::integral_token(token).is_some()
                                || Self::type_keyword(token)
                                || (token.kind == TokenKind::AmsDigital
                                    && matches!(token.text.as_deref(), Some("time" | "realtime")))
                        })))
            {
                break;
            }
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }

        if !in_port_list {
            self.expect(TokenKind::Semicolon)?;
        }
        if sv && let Some(module) = module {
            for parameter in &decls {
                if inner.is_empty() {
                    if generate::packed::vector_pattern_default(parameter) {
                        module
                            .packed_rows
                            .entry(parameter.name.clone())
                            .or_default();
                    }
                    continue;
                }
                module
                    .packed_rows
                    .insert(parameter.name.clone(), inner.clone());
            }
        }
        Ok(decls)
    }

    /// Parse a parameter alias declaration: aliasparam alias = target ;
    ///
    /// The right-hand side is strictly a parameter identifier (not an
    /// expression); the semantic phase validates that the target exists.
    fn parse_aliasparam(&mut self) -> Result<AliasParamDecl, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'aliasparam'

        let alias = self.expect_identifier("alias name")?;
        self.expect(TokenKind::Assign_)?;
        let target = self.expect_identifier("target parameter name")?;
        self.expect(TokenKind::Semicolon)?;

        Ok(AliasParamDecl {
            alias: alias.into(),
            target: target.into(),
            span: start.extend(self.previous_span()),
        })
    }

    /// Extract `desc`/`units` strings from an attribute list
    fn extract_param_attributes(attributes: &[Attribute]) -> (Option<SmolStr>, Option<SmolStr>) {
        let mut description = None;
        let mut units = None;
        for attr in attributes {
            let value = match &attr.value {
                Some(Expression::StringLit(s)) => Some(s.value.clone()),
                _ => None,
            };
            match attr.name.as_str() {
                "desc" | "info" => description = value,
                "units" | "unit" => units = value,
                _ => {}
            }
        }
        (description, units)
    }

    /// `'{"a", ...}` or `{"a", ...}` after `from` or `exclude`: a string
    /// parameter's value set.
    fn at_string_value_set(&self) -> bool {
        (self.check(TokenKind::AssignmentPatternStart) || self.check(TokenKind::LBrace))
            && self.peek_is(TokenKind::StringLiteral)
    }

    /// Parse `'{"a", "b"}` (or `{"a", "b"}`) after `from`/`exclude`.
    fn parse_string_value_set(&mut self, excluded: bool) -> Result<StringValueSet, ParseError> {
        let start = self.current_span();
        self.advance(); // `'{` or `{`
        let mut values = Vec::new();
        loop {
            if !self.check(TokenKind::StringLiteral) {
                return Err(self.error(ParseErrorKind::Expected {
                    expected: "a string in the parameter value set".to_string(),
                    found: self.current().describe(),
                }));
            }
            values.push(self.current().text.clone().unwrap_or_default().into());
            self.advance();
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RBrace)?;
        Ok(StringValueSet {
            excluded,
            values,
            span: start.extend(self.previous_span()),
        })
    }

    /// An excluded point can itself be parenthesized. Look for the interval
    /// separator, ignoring colons in nested selects and conditional expressions.
    fn at_excluded_interval(&self) -> bool {
        if !self.check(TokenKind::LParen) {
            return self.check(TokenKind::LBracket);
        }
        let (mut depth, mut conditionals) = (0usize, 0usize);
        for token in &self.tokens[self.pos + 1..] {
            match token.kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                TokenKind::Question if depth == 0 => conditionals += 1,
                TokenKind::Colon if depth == 0 => {
                    if conditionals == 0 {
                        return true;
                    }
                    conditionals -= 1;
                }
                TokenKind::Semicolon => break,
                _ => {}
            }
        }
        false
    }

    /// Parse a single range bound: `[lb:ub]`, `(lb:ub)`, `[lb:ub)`, `(lb:ub]`
    fn parse_range_bound(&mut self, excluded: bool) -> Result<RangeBound, ParseError> {
        let start = self.current_span();

        let lower_inclusive = if self.match_token(TokenKind::LBracket) {
            true
        } else if self.match_token(TokenKind::LParen) {
            false
        } else {
            return Err(self.error(ParseErrorKind::Expected {
                expected: "'[' or '('".to_string(),
                found: self.current().describe(),
            }));
        };

        let lower = if self.check(TokenKind::Minus) && self.peek_is(TokenKind::Inf) {
            self.advance();
            self.advance();
            None
        } else {
            Some(self.parse_expression()?)
        };

        self.expect(TokenKind::Colon)?;

        let upper = if self.match_token(TokenKind::Inf) {
            None
        } else if self.check(TokenKind::Plus) && self.peek_is(TokenKind::Inf) {
            self.advance();
            self.advance();
            None
        } else {
            Some(self.parse_expression()?)
        };

        let upper_inclusive = if self.match_token(TokenKind::RBracket) {
            true
        } else if self.match_token(TokenKind::RParen) {
            false
        } else {
            return Err(self.error(ParseErrorKind::Expected {
                expected: "']' or ')'".to_string(),
                found: self.current().describe(),
            }));
        };

        Ok(RangeBound {
            excluded,
            lower,
            lower_inclusive,
            upper,
            upper_inclusive,
            span: start.extend(self.previous_span()),
        })
    }

    /// Parse variable declaration: real/integer var1[dims][= init], var2, ...;
    fn parse_variable_decl(&mut self) -> Result<VariableDecl, ParseError> {
        let start = self.current_span();
        let var_type = if self.match_token(TokenKind::Real) {
            VarType::Real
        } else if self.check(TokenKind::AmsDigital)
            && self.current().text.as_deref() == Some("realtime")
        {
            // IEEE 1364-2005 section 4.8: `realtime` is declared and used
            // exactly as `real`.
            self.advance();
            VarType::Real
        } else if self.match_token(TokenKind::Integer) {
            VarType::Integer
        } else if self.match_token(TokenKind::String) {
            VarType::String
        } else {
            return Err(self.error(ParseErrorKind::Expected {
                expected: "type".to_string(),
                found: self.current().describe(),
            }));
        };

        let mut items = Vec::new();
        loop {
            let item_span = self.current_span();
            let name = self.expect_variable_name()?;

            let dimensions = self.parse_unpacked_dimensions()?;

            // Optional initializer
            let init = if self.match_token(TokenKind::Assign_) {
                Some(
                    self.parse_expression()?
                        .into_unpacked_array_value(dimensions.len()),
                )
            } else {
                None
            };

            if var_type == VarType::Integer && init.as_ref().is_some_and(assignment_pattern) {
                self.pattern_targets.names.insert(name.as_str().into());
            }
            items.push(VariableItem {
                name: name.into(),
                dimensions,
                init,
                span: item_span.extend(self.previous_span()),
            });

            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }

        self.expect(TokenKind::Semicolon)?;
        Ok(VariableDecl {
            var_type,
            items,
            attributes: Vec::new(),
            span: start.extend(self.previous_span()),
        })
    }

    fn parse_net_names(
        &mut self,
        context: &str,
    ) -> Result<(Vec<SmolStr>, Vec<(SmolStr, Vec<ArrayDimension>)>), ParseError> {
        let mut names = Vec::new();
        let mut dimensions = Vec::new();
        loop {
            let name: SmolStr = self.expect_identifier(context)?.into();
            let mut axes = Vec::new();
            while self.match_token(TokenKind::LBracket) {
                let start = self.previous_span();
                let left = self.parse_expression()?;
                self.expect(TokenKind::Colon)?;
                let right = self.parse_expression()?;
                self.expect(TokenKind::RBracket)?;
                axes.push(ArrayDimension {
                    start: left,
                    end: right,
                    by_size: false,
                    span: start.extend(self.previous_span()),
                });
            }
            if !axes.is_empty() {
                dimensions.push((name.clone(), axes));
            }
            names.push(name);
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        Ok((names, dimensions))
    }

    /// Preserve both a bus range and per-name unpacked axes until elaboration.
    fn parse_net_decl(&mut self) -> Result<NetDecl, ParseError> {
        let start = self.current_span();
        let discipline = self.expect_identifier("discipline")?;
        let range = self.parse_optional_vector_range()?;
        // Cadence writes a net's inherited-connection properties between its
        // discipline and its names.
        let attributes = self.parse_attributes()?;
        let (names, dimensions) = self.parse_net_names("node name")?;
        self.expect(TokenKind::Semicolon)?;
        Ok(NetDecl {
            dimensions,
            range,
            discipline: Some(discipline.into()),
            names,
            is_ground: false,
            is_internal: false,
            attributes,
            span: start.extend(self.previous_span()),
        })
    }

    fn parse_ground_decl(&mut self) -> Result<NetDecl, ParseError> {
        let start = self.current_span();
        self.advance();
        let discipline = self.parse_discrete_discipline(false)?;
        let range = self.parse_optional_vector_range()?;
        let (names, dimensions) = self.parse_net_names("ground name")?;
        self.expect(TokenKind::Semicolon)?;
        Ok(NetDecl {
            dimensions,
            range,
            discipline,
            names,
            is_ground: true,
            is_internal: false,
            attributes: Vec::new(),
            span: start.extend(self.previous_span()),
        })
    }

    /// Parse analog block
    fn parse_analog_block(&mut self) -> Result<AnalogBlock, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'analog'

        let stmt = self.parse_analog_statement()?;
        let statements = Self::flatten_block_statement(stmt);

        Ok(AnalogBlock {
            statements,
            span: start.extend(self.previous_span()),
        })
    }

    /// Flatten a trivial begin/end wrapper; named blocks and blocks with
    /// local declarations must keep their structure.
    fn flatten_block_statement(stmt: AnalogStatement) -> Vec<AnalogStatement> {
        match stmt {
            AnalogStatement::Block(block) if block.name.is_none() && block.variables.is_empty() => {
                block.statements
            }
            other => vec![other],
        }
    }

    /// Parse analog function declaration
    ///
    /// Syntax: `analog function [return_type] function_name;`
    ///            input/output declarations;
    ///            variable declarations;
    ///            begin ... end
    ///         endfunction
    fn parse_analog_function(&mut self) -> Result<FunctionDef, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'analog'
        self.expect(TokenKind::Function)?; // consume 'function'

        // Parse optional return type (real, integer) - defaults to real
        let return_type = if self.check(TokenKind::Real) {
            self.advance();
            VarType::Real
        } else if self.check(TokenKind::Integer) {
            self.advance();
            VarType::Integer
        } else {
            VarType::Real // default
        };

        // Parse function name
        let name = self.expect_identifier("function name")?;
        self.expect(TokenKind::Semicolon)?;

        // Parse function body: input/output declarations, variable declarations, statements
        let mut params: Vec<FunctionParam> = Vec::new();
        let mut localparams = Vec::new();
        // The type each argument was given, and where its name is written.
        let mut explicit_types: Vec<(Option<VarType>, Span)> = Vec::new();
        let mut statements: Vec<AnalogStatement> = Vec::new();
        let mut local_vars: Vec<VariableDecl> = Vec::new();

        while !self.check(TokenKind::Endfunction) && !self.at_end() {
            match self.current().kind {
                TokenKind::Input | TokenKind::Output | TokenKind::Inout => {
                    let param_start = self.current_span();
                    let direction = match self.current().kind {
                        TokenKind::Input => ParamDirection::Input,
                        TokenKind::Output => ParamDirection::Output,
                        _ => ParamDirection::Inout,
                    };
                    self.advance();
                    let explicit = self.check(TokenKind::Real) || self.check(TokenKind::Integer);
                    let param_type = self.parse_optional_var_type();
                    // `input [0:2] a;` and `input a[0:2];` both declare an
                    // array argument (Verilog-AMS LRM 2.4 section 4.7.1).
                    let shared = self.parse_unpacked_dimensions()?;
                    loop {
                        let name_span = self.current_span();
                        let pname = self.expect_identifier("identifier")?;
                        let own = self.parse_unpacked_dimensions()?;
                        let argument_error = |detail: &str| {
                            ParseError::new(
                                ParseErrorKind::InvalidParameter(format!(
                                    "Analog function argument '{pname}' {detail}"
                                )),
                                name_span,
                            )
                        };
                        if params.iter().any(|parameter| parameter.name == pname) {
                            return Err(argument_error("is declared twice; remove one."));
                        }
                        if !shared.is_empty() && !own.is_empty() {
                            return Err(argument_error(
                                "has a range before and after its name; keep one.",
                            ));
                        }
                        explicit_types.push((explicit.then_some(param_type), name_span));
                        params.push(FunctionParam {
                            name: pname.into(),
                            param_type,
                            direction,
                            dimensions: if own.is_empty() { shared.clone() } else { own },
                            direction_dimensions: Vec::new(),
                            span: param_start,
                        });
                        if !self.match_token(TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(TokenKind::Semicolon)?;
                }
                TokenKind::Parameter | TokenKind::Localparam => {
                    localparams.extend(self.parse_parameter(&[])?);
                }
                TokenKind::Real | TokenKind::Integer => {
                    // Variable declaration inside function
                    let var = self.parse_variable_decl()?;
                    local_vars.push(var);
                }
                TokenKind::Begin => {
                    // Function body
                    let block = self.parse_block_statement()?;
                    statements.push(block);
                }
                _ => {
                    if self.check(TokenKind::Semicolon) {
                        self.advance();
                    } else {
                        statements.push(self.parse_analog_statement()?);
                    }
                }
            }
        }

        self.expect(TokenKind::Endfunction)?;

        // Non-ANSI argument types are separate declarations, in either order:
        // `input x; integer x;` declares an integer input, not a real input
        // accompanied by an unused local with the same name.
        for declaration in &mut local_vars {
            let mut locals = Vec::new();
            for item in std::mem::take(&mut declaration.items) {
                if let Some(index) = params
                    .iter()
                    .position(|parameter| parameter.name == item.name)
                {
                    let argument_error = |detail: &str| {
                        ParseError::new(
                            ParseErrorKind::InvalidParameter(format!(
                                "Analog function argument '{}' {detail}",
                                item.name
                            )),
                            item.span,
                        )
                    };
                    if explicit_types[index]
                        .0
                        .is_some_and(|value| value != declaration.var_type)
                    {
                        return Err(argument_error(
                            "is declared with two different types; keep one.",
                        ));
                    }
                    if item.init.is_some() {
                        return Err(argument_error(
                            "cannot have an initial value; each call gives it its value.",
                        ));
                    }
                    params[index].param_type = declaration.var_type;
                    if !item.dimensions.is_empty() {
                        params[index].direction_dimensions =
                            std::mem::replace(&mut params[index].dimensions, item.dimensions);
                    }
                    explicit_types[index].0 = Some(declaration.var_type);
                } else {
                    locals.push(item);
                }
            }
            declaration.items = locals;
        }
        local_vars.retain(|declaration| !declaration.items.is_empty());
        if !localparams.is_empty() {
            let mut names: std::collections::HashSet<&str> = std::iter::once(name.as_str())
                .chain(params.iter().map(|argument| argument.name.as_str()))
                .chain(local_vars.iter().flat_map(|declaration| {
                    declaration.items.iter().map(|item| item.name.as_str())
                }))
                .collect();
            for local in &localparams {
                if !names.insert(local.name.as_str()) {
                    return Err(self.error(ParseErrorKind::InvalidParameter(format!(
                        "duplicate declaration of '{}' in analog function '{name}'",
                        local.name
                    ))));
                }
            }
        }

        Ok(FunctionDef {
            name: name.into(),
            return_type,
            params,
            localparams,
            locals: local_vars,
            body: AnalogBlock {
                statements,
                span: start.extend(self.previous_span()),
            },
            span: start.extend(self.previous_span()),
        })
    }

    /// Parse optional variable type (real, integer)
    fn parse_optional_var_type(&mut self) -> VarType {
        if self.check(TokenKind::Real) {
            self.advance();
            VarType::Real
        } else if self.check(TokenKind::Integer) {
            self.advance();
            VarType::Integer
        } else {
            VarType::Real // default for analog functions
        }
    }

    /// Parse an analog statement
    fn parse_analog_statement(&mut self) -> Result<AnalogStatement, ParseError> {
        self.parse_analog_statement_level()
    }

    /// One analog statement, a level below the statement that contains it.
    fn parse_analog_statement_level(&mut self) -> Result<AnalogStatement, ParseError> {
        // Attribute instances may precede statements; parse and discard
        if self.check(TokenKind::LParen) && self.peek_is(TokenKind::Star) {
            self.parse_attributes()?;
        }

        let start = self.current_span();

        match self.current().kind {
            TokenKind::Begin => self.parse_block_statement(),
            TokenKind::If => self.parse_if_statement(),
            TokenKind::For => self.parse_for_statement(),
            TokenKind::While => self.parse_while_statement(),
            TokenKind::Repeat => self.parse_repeat_statement(),
            TokenKind::Case => self.parse_case_statement(),
            TokenKind::At => self.parse_event_control(),
            TokenKind::Semicolon => {
                self.advance();
                Ok(AnalogStatement::Null(start))
            }
            TokenKind::Else => Err(self.error(ParseErrorKind::Misplaced(
                "`else` follows no `if`; an `if` controls only the one statement after it, \
                 so put several statements in `begin` ... `end`"
                    .into(),
            ))),
            // Handle both identifiers and keywords that can be used as variable names
            TokenKind::Identifier | TokenKind::EscapedIdentifier | TokenKind::SystemIdentifier => {
                self.parse_assignment_or_contribution()
            }
            // Verilog-AMS has analog `casez`/`casex`; they are not digital
            // constructs here, only ones this compiler does not implement.
            TokenKind::Casez | TokenKind::Casex if self.is_digital_statement_start() => Err(self
                .error(ParseErrorKind::UnsupportedConstruct {
                    context: "analog statement".into(),
                    found: format!(
                        "`{}`: Verilog-AMS permits it in an analog block, but this \
                         compiler implements only `case` there",
                        self.current().kind.spelling().trim_matches('\'')
                    ),
                })),
            _ if self.is_digital_statement_start() => Err(self.unsupported_ams_construct()),
            _ => {
                // Keywords might be used as variable names (e.g., voltage, current)
                // Try to parse as assignment/contribution
                self.parse_assignment_or_contribution()
            }
        }
    }

    /// Parse repeat loop: repeat (count) statement
    fn parse_repeat_statement(&mut self) -> Result<AnalogStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'repeat'

        self.expect(TokenKind::LParen)?;
        let count = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;

        let body = Box::new(self.parse_analog_statement()?);

        Ok(AnalogStatement::Repeat(RepeatStmt {
            count,
            body,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Parse begin...end block
    fn parse_block_statement(&mut self) -> Result<AnalogStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'begin'

        // Optional block name: begin : block_name
        let name = if self.match_token(TokenKind::Colon) {
            Some(self.expect_identifier("block name")?.into())
        } else {
            None
        };

        let mut statements = Vec::new();
        let mut variables = Vec::new();
        let mut parameters = Vec::new();
        while !self.check(TokenKind::End) {
            if self.at_block_closer() {
                // `endmodule` or the end of the file cannot start a statement:
                // the block's own `end` is missing, so say so where it opened.
                return Err(ParseError::new(
                    ParseErrorKind::Unclosed {
                        construct: "'begin'".into(),
                        terminator: "'end'",
                        found: self.current().describe(),
                    },
                    start,
                ));
            }
            if self.at_ignored_directive() {
                self.skip_directive()?;
                continue;
            }
            // Attributes may decorate block-local declarations (for example
            // operating-point metadata emitted by CMC model macros). They do
            // not change local-variable semantics, but must be consumed before
            // deciding whether the next item is a declaration or statement.
            self.parse_attributes()?;
            // Block-local variable declarations (LRM allows them in named
            // blocks; accept them in unnamed blocks for robustness)
            let start = self.pos;
            if matches!(
                self.current().kind,
                TokenKind::Real | TokenKind::Integer | TokenKind::String
            ) {
                match self.parse_variable_decl() {
                    Ok(declaration) => variables.push(declaration),
                    Err(error) => self.recover(error, start)?,
                }
            } else if matches!(
                self.current().kind,
                TokenKind::Parameter | TokenKind::Localparam
            ) {
                match self.parse_parameter(&[]) {
                    Ok(declarations) => parameters.extend(declarations),
                    Err(error) => self.recover(error, start)?,
                }
            } else {
                match self.parse_analog_statement() {
                    Ok(statement) => statements.push(statement),
                    Err(error) => self.recover(error, start)?,
                }
            }
        }

        self.expect(TokenKind::End)?;
        Ok(AnalogStatement::Block(BlockStmt {
            name,
            statements,
            variables,
            parameters,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Parse if statement
    fn parse_if_statement(&mut self) -> Result<AnalogStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'if'

        self.expect(TokenKind::LParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;

        let then_branch = Box::new(self.parse_analog_statement()?);
        let else_branch = if self.match_token(TokenKind::Else) {
            Some(Box::new(self.parse_analog_statement()?))
        } else {
            None
        };

        Ok(AnalogStatement::Conditional(ConditionalStmt {
            condition,
            then_branch,
            else_branch,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Parse for loop
    fn parse_for_statement(&mut self) -> Result<AnalogStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'for'

        self.expect(TokenKind::LParen)?;

        // Initialization: var = expr
        let var = self.expect_identifier("loop variable")?;
        self.expect(TokenKind::Assign_)?;
        let init = self.parse_expression()?;
        self.expect(TokenKind::Semicolon)?;

        // Condition
        let condition = self.parse_expression()?;
        self.expect(TokenKind::Semicolon)?;

        // Update: var = expr
        let update_var = self.expect_identifier("loop variable")?;
        self.expect(TokenKind::Assign_)?;
        let update_val = self.parse_expression()?;
        let update = Box::new(AssignmentStmt {
            target: LValue::Variable {
                name: update_var.into(),
                span: self.previous_span(),
            },
            value: update_val,
            span: self.previous_span(),
        });

        self.expect(TokenKind::RParen)?;
        let body = Box::new(self.parse_analog_statement()?);

        Ok(AnalogStatement::For(ForStmt {
            var: var.into(),
            init,
            condition,
            update,
            body,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Parse while loop
    fn parse_while_statement(&mut self) -> Result<AnalogStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'while'

        self.expect(TokenKind::LParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;

        let body = Box::new(self.parse_analog_statement()?);

        Ok(AnalogStatement::While(WhileStmt {
            condition,
            body,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Parse case statement
    fn parse_case_statement(&mut self) -> Result<AnalogStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'case'

        self.expect(TokenKind::LParen)?;
        let expr = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;

        let mut items = Vec::new();
        let mut default = None;

        while !self.check(TokenKind::Endcase) && !self.at_end() {
            if self.match_token(TokenKind::Default) {
                // The colon after 'default' is optional per the LRM
                self.match_token(TokenKind::Colon);
                default = Some(Box::new(self.parse_analog_statement()?));
            } else {
                let item = self.parse_case_item()?;
                items.push(item);
            }
        }

        self.expect(TokenKind::Endcase)?;
        Ok(AnalogStatement::Case(CaseStmt {
            expr,
            items,
            default,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Parse a single case item
    fn parse_case_item(&mut self) -> Result<CaseItem, ParseError> {
        let start = self.current_span();
        let mut matches = Vec::new();

        loop {
            matches.push(self.parse_expression()?);
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }

        self.expect(TokenKind::Colon)?;
        let statement = Box::new(self.parse_analog_statement()?);

        Ok(CaseItem {
            matches,
            statement,
            span: start.extend(self.previous_span()),
        })
    }

    /// Parse event control: @(event) statement
    fn parse_event_control(&mut self) -> Result<AnalogStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume '@'

        self.expect(TokenKind::LParen)?;
        let event = self.parse_event_expr()?;
        self.expect(TokenKind::RParen)?;

        let statement = Box::new(self.parse_analog_statement()?);

        Ok(AnalogStatement::EventControl(EventControlStmt {
            event,
            statement,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Parse event expression (with `or` lists, or `,` lists: LRM 2.4
    /// syntax 5-13 makes the two separators the same)
    fn parse_event_expr(&mut self) -> Result<EventExpr, ParseError> {
        let start = self.current_span();
        let mut left = self.parse_event_primary()?;

        // `or` is not a reserved word; it arrives as an identifier
        loop {
            if self.check(TokenKind::Identifier) && self.current().text.as_deref() == Some("or") {
                self.advance();
            } else if !self.match_token(TokenKind::Comma) {
                break;
            }
            let right = self.parse_event_primary()?;
            left = EventExpr::Or {
                left: Box::new(left),
                right: Box::new(right),
                span: start.extend(self.previous_span()),
            };
        }

        Ok(left)
    }

    /// Parse a single event term
    fn parse_event_primary(&mut self) -> Result<EventExpr, ParseError> {
        // The final enable may be omitted with its comma. Unlike the
        // preceding optional positions, it cannot be an explicit null.
        fn event_enable(
            name: &str,
            operand: Option<Expression>,
        ) -> Result<Option<Box<Expression>>, ParseError> {
            match operand {
                Some(Expression::NullArgument(span)) => Err(ParseError::new(
                    ParseErrorKind::InvalidEventExpression(format!(
                        "{name} enable may not be null"
                    )),
                    span,
                )),
                value => Ok(value.map(Box::new)),
            }
        }
        let start = self.current_span();

        match self.current().kind {
            // initial_step arrives as the `initial` keyword followed by
            // `_step`? No - `initial_step` lexes as one identifier; the
            // `initial` keyword appears for bare @(initial) robustness.
            TokenKind::Initial => {
                self.advance();
                let analyses = self.parse_step_event_analysis_args("initial_step")?;
                Ok(EventExpr::InitialStep {
                    analyses,
                    span: start.extend(self.previous_span()),
                })
            }
            TokenKind::Final => {
                self.advance();
                let analyses = self.parse_step_event_analysis_args("final_step")?;
                Ok(EventExpr::FinalStep {
                    analyses,
                    span: start.extend(self.previous_span()),
                })
            }
            TokenKind::Cross => {
                self.advance();
                let args = self.parse_arg_list()?;
                if args.is_empty() {
                    return Err(self.error(ParseErrorKind::InvalidAnalogStatement));
                }
                let mut args = args.into_iter();
                let signal = args.next().unwrap();
                if matches!(signal, Expression::NullArgument(_)) {
                    return Err(self.error(ParseErrorKind::InvalidEventExpression(
                        "cross expression may not be null".into(),
                    )));
                }
                let direction = args
                    .next()
                    .filter(|arg| !matches!(arg, Expression::NullArgument(_)))
                    .map(Box::new);
                let time_tol = args
                    .next()
                    .filter(|arg| !matches!(arg, Expression::NullArgument(_)))
                    .map(Box::new);
                let expr_tol = args
                    .next()
                    .filter(|arg| !matches!(arg, Expression::NullArgument(_)))
                    .map(Box::new);
                let enable = event_enable("cross", args.next())?;
                if args.next().is_some() {
                    return Err(self.error(ParseErrorKind::InvalidEventExpression(
                        "cross event accepts at most 5 arguments".into(),
                    )));
                }
                if (time_tol.is_some() || expr_tol.is_some()) && direction.is_none() {
                    return Err(self.error(ParseErrorKind::InvalidEventExpression(
                        "cross tolerances require a defined direction".into(),
                    )));
                }
                if expr_tol.is_some() && time_tol.is_none() {
                    return Err(self.error(ParseErrorKind::InvalidEventExpression(
                        "cross expr_tol requires time_tol".into(),
                    )));
                }
                Ok(EventExpr::Cross {
                    signal,
                    direction,
                    time_tol,
                    expr_tol,
                    enable,
                    span: start.extend(self.previous_span()),
                })
            }
            TokenKind::Above => {
                self.advance();
                let args = self.parse_arg_list()?;
                if args.is_empty() {
                    return Err(self.error(ParseErrorKind::InvalidAnalogStatement));
                }
                let mut args = args.into_iter();
                let signal = args.next().unwrap();
                if matches!(signal, Expression::NullArgument(_)) {
                    return Err(self.error(ParseErrorKind::InvalidEventExpression(
                        "above expression may not be null".into(),
                    )));
                }
                let time_tol = args
                    .next()
                    .filter(|arg| !matches!(arg, Expression::NullArgument(_)))
                    .map(Box::new);
                let expr_tol = args
                    .next()
                    .filter(|arg| !matches!(arg, Expression::NullArgument(_)))
                    .map(Box::new);
                let enable = event_enable("above", args.next())?;
                if args.next().is_some() {
                    return Err(self.error(ParseErrorKind::InvalidEventExpression(
                        "above event accepts at most 4 arguments".into(),
                    )));
                }
                if expr_tol.is_some() && time_tol.is_none() {
                    return Err(self.error(ParseErrorKind::InvalidEventExpression(
                        "above expr_tol requires time_tol".into(),
                    )));
                }
                Ok(EventExpr::Above {
                    signal,
                    time_tol,
                    expr_tol,
                    enable,
                    span: start.extend(self.previous_span()),
                })
            }
            TokenKind::Timer => {
                self.advance();
                let args = self.parse_arg_list()?;
                if args.is_empty() {
                    return Err(self.error(ParseErrorKind::InvalidAnalogStatement));
                }
                let mut args = args.into_iter();
                let start_time = args.next().unwrap();
                if matches!(start_time, Expression::NullArgument(_)) {
                    return Err(ParseError::new(
                        ParseErrorKind::InvalidEventExpression(
                            "timer start_time may not be null".into(),
                        ),
                        start_time.span(),
                    ));
                }
                let period = args
                    .next()
                    .filter(|arg| !matches!(arg, Expression::NullArgument(_)))
                    .map(Box::new);
                let time_tol = args
                    .next()
                    .filter(|arg| !matches!(arg, Expression::NullArgument(_)))
                    .map(Box::new);
                let enable = event_enable("timer", args.next())?;
                if args.next().is_some() {
                    return Err(self.error(ParseErrorKind::InvalidEventExpression(
                        "timer event accepts at most 4 arguments".into(),
                    )));
                }
                Ok(EventExpr::Timer {
                    start: start_time,
                    period,
                    time_tol,
                    enable,
                    span: start.extend(self.previous_span()),
                })
            }
            TokenKind::Posedge => {
                self.advance();
                let signal = self.parse_expression()?;
                Ok(EventExpr::Posedge {
                    signal,
                    span: start.extend(self.previous_span()),
                })
            }
            TokenKind::Negedge => {
                self.advance();
                let signal = self.parse_expression()?;
                Ok(EventExpr::Negedge {
                    signal,
                    span: start.extend(self.previous_span()),
                })
            }
            TokenKind::Identifier => {
                let name = self.current().text.clone().unwrap_or_default();
                match name.as_str() {
                    "initial_step" => {
                        self.advance();
                        let analyses = self.parse_step_event_analysis_args("initial_step")?;
                        Ok(EventExpr::InitialStep {
                            analyses,
                            span: start.extend(self.previous_span()),
                        })
                    }
                    "final_step" => {
                        self.advance();
                        let analyses = self.parse_step_event_analysis_args("final_step")?;
                        Ok(EventExpr::FinalStep {
                            analyses,
                            span: start.extend(self.previous_span()),
                        })
                    }
                    // A bare operand: the state change event of Verilog-AMS
                    // LRM 2.4 section 5.10.5, which semantic analysis binds
                    // to a discrete signal or refuses.
                    _ => {
                        let signal = self.parse_expression()?;
                        Ok(EventExpr::Change {
                            signal,
                            span: start.extend(self.previous_span()),
                        })
                    }
                }
            }
            _ => {
                let signal = self.parse_expression()?;
                Ok(EventExpr::Change {
                    signal,
                    span: start.extend(self.previous_span()),
                })
            }
        }
    }

    /// Parse the optional constant-string analysis filters accepted by
    /// `initial_step` and `final_step`.
    fn parse_step_event_analysis_args(
        &mut self,
        event_name: &str,
    ) -> Result<Vec<StringLit>, ParseError> {
        if !self.check(TokenKind::LParen) {
            return Ok(Vec::new());
        }

        self.parse_arg_list()?
            .into_iter()
            .map(|arg| match arg {
                Expression::StringLit(value) => Ok(value),
                _ => Err(self.error(ParseErrorKind::InvalidEventExpression(format!(
                    "{event_name} analysis filters must be string literals"
                )))),
            })
            .collect()
    }

    /// Parse assignment or contribution statement
    fn parse_assignment_or_contribution(&mut self) -> Result<AnalogStatement, ParseError> {
        let start = self.current_span();
        let saved_pos = self.pos; // Save position for backtracking

        // Any access function (V, I, Pwr, Temp, ...) followed by a node list
        // and `<+` is a contribution; `:` introduces an indirect
        // contribution `V(x): lhs == rhs;`
        if self.check(TokenKind::Identifier) && self.peek_is(TokenKind::LParen) {
            // Try to parse as branch access
            if let Ok(access) = self.try_parse_branch_access() {
                if self.check(TokenKind::Assign_) {
                    let (BranchAccess::Nodes {
                        access: function, ..
                    }
                    | BranchAccess::Branch {
                        access: function, ..
                    }) = &access;
                    return Err(self.error(ParseErrorKind::UnexpectedToken(format!(
                        "'=' after the access function {function}(...): use '<+' to \
                         contribute to a branch; '=' assigns only to variables"
                    ))));
                }
                if self.match_token(TokenKind::Contribute) {
                    let value = self.parse_expression()?;
                    self.expect(TokenKind::Semicolon)?;
                    return Ok(AnalogStatement::Contribution(ContributionStmt {
                        target: access,
                        value,
                        span: start.extend(self.previous_span()),
                    }));
                } else if self.match_token(TokenKind::Colon) {
                    // Indirect branch assignment: the equation parses as a
                    // single expression whose top-level operator must be ==
                    let equation = self.parse_expression()?;
                    self.expect(TokenKind::Semicolon)?;
                    let Expression::Binary(BinaryExpr {
                        op: BinaryOp::Eq,
                        left,
                        right,
                        ..
                    }) = equation
                    else {
                        return Err(ParseError::new(
                            ParseErrorKind::Expected {
                                expected: "lhs == rhs equation in indirect contribution"
                                    .to_string(),
                                found: "expression without a top-level ==".to_string(),
                            },
                            start.extend(self.previous_span()),
                        ));
                    };
                    return Ok(AnalogStatement::IndirectContribution(
                        IndirectContributionStmt {
                            branch: access,
                            lhs: *left,
                            rhs: *right,
                            span: start.extend(self.previous_span()),
                        },
                    ));
                } else {
                    // Not a contribution, restore position and parse as normal
                    self.pos = saved_pos;
                }
            } else {
                // Failed to parse branch access, restore position
                self.pos = saved_pos;
            }
        }

        // Check for system task call ($strobe, $display, $write, etc.)
        if self.check(TokenKind::SystemIdentifier) && !self.is_root_reference() {
            let sys_name = self.current().text.clone().unwrap_or_default();
            self.advance();

            // Parse arguments if present
            let mut args = Vec::new();
            if self.match_token(TokenKind::LParen) {
                if !self.check(TokenKind::RParen) {
                    args.push(self.parse_expression()?);
                    while self.match_token(TokenKind::Comma) {
                        args.push(self.parse_expression()?);
                    }
                }
                self.expect(TokenKind::RParen)?;
            }
            self.expect(TokenKind::Semicolon)?;

            return Ok(AnalogStatement::Call(CallStmt {
                name: sys_name.into(),
                args,
                span: start.extend(self.previous_span()),
            }));
        }

        // Must be assignment (to a scalar variable or an array element)
        let name = self.parse_reference_name("variable")?;

        let target = if self.match_token(TokenKind::LBracket) {
            let index = self.parse_expression()?;
            self.expect(TokenKind::RBracket)?;
            let mut additional_indices = Vec::new();
            while self.match_token(TokenKind::LBracket) {
                additional_indices.push(self.parse_expression()?);
                self.expect(TokenKind::RBracket)?;
            }
            LValue::ArrayAccess {
                normalized: false,
                name,
                index: Box::new(index),
                additional_indices,
                span: start,
            }
        } else {
            LValue::Variable { name, span: start }
        };

        if self.check(TokenKind::Contribute) {
            let (LValue::Variable { name, .. } | LValue::ArrayAccess { name, .. }) = &target;
            return Err(self.error(ParseErrorKind::UnexpectedToken(format!(
                "'<+' after '{name}', which is not an access function: '<+' contributes only \
                 to a branch such as V(p, n) or I(p, n); assign a variable with '='"
            ))));
        }
        self.expect(TokenKind::Assign_)?;
        let value = self.parse_expression()?;
        self.expect(TokenKind::Semicolon)?;

        Ok(AnalogStatement::Assignment(AssignmentStmt {
            target,
            value,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Try to parse a branch access (V(a,b), I(a,b), Pwr(t), ...)
    fn try_parse_branch_access(&mut self) -> Result<BranchAccess, ParseError> {
        let start = self.current_span();
        let access = self.expect_identifier("access function")?;

        self.expect(TokenKind::LParen)?;
        if self.match_token(TokenKind::Lt) {
            let (name, index) = self.parse_port_branch_operand()?;
            self.expect(TokenKind::Gt)?;
            self.expect(TokenKind::RParen)?;
            return Ok(BranchAccess::Branch {
                access: access.into(),
                kind: None,
                name,
                index,
                span: start.extend(self.previous_span()),
            });
        }

        let (pos, pos_indices) = self.parse_node_operand()?;
        let (neg, neg_indices) = if self.match_token(TokenKind::Comma) {
            let (name, index) = self.parse_node_operand()?;
            (Some(name), index)
        } else {
            (None, Vec::new())
        };
        self.expect(TokenKind::RParen)?;

        Ok(BranchAccess::Nodes {
            pos_indices,
            neg_indices,
            access: access.into(),
            kind: None,
            pos,
            neg,
            span: start.extend(self.previous_span()),
        })
    }

    fn parse_port_branch_operand(
        &mut self,
    ) -> Result<(SmolStr, Option<Box<Expression>>), ParseError> {
        let (name, mut indices) = self.parse_node_operand()?;
        if indices.len() > 1 {
            return Err(self.error(ParseErrorKind::InvalidExpression));
        }
        Ok((name, indices.pop().map(Box::new)))
    }

    fn parse_node_operand(&mut self) -> Result<(SmolStr, Vec<Expression>), ParseError> {
        let name = self.parse_reference_endpoint("node", true)?;
        let mut indices = Vec::new();
        while self.match_token(TokenKind::LBracket) {
            indices.push(self.parse_expression()?);
            self.expect(TokenKind::RBracket)?;
        }
        Ok((name, indices))
    }

    // Expression parsing (Pratt parser / precedence climbing)

    /// Parse an expression
    fn parse_expression(&mut self) -> Result<Expression, ParseError> {
        self.parse_ternary()
    }

    /// Parse ternary conditional
    ///
    /// A right-nested chain `a ? x : b ? y : c` is read in a loop: each
    /// then-branch is a nested expression, but the else-branch continues the
    /// chain at its conditional's level, so a chain of any length is read
    /// without recursion.
    fn parse_ternary(&mut self) -> Result<Expression, ParseError> {
        let mut arms = Vec::new();
        let tail = loop {
            let start = self.current_span();
            let condition = self.parse_binary(1)?;
            if !self.match_token(TokenKind::Question) {
                break condition;
            }
            self.operator_attributes()?;
            let then_expr = self.parse_expression()?;
            self.expect(TokenKind::Colon)?;
            arms.push((condition, then_expr, start));
        };
        let end = self.previous_span();
        let arms = arms
            .into_iter()
            .map(|(condition, then_expr, start)| (condition, then_expr, start.extend(end)));
        Ok(ConditionalExpr::from_arms(arms, tail))
    }

    /// Climb only the precedence levels the expression uses. This keeps a
    /// single binary parser frame per nested call or parenthesis when its
    /// operand is a simple name, even on the browser's fixed stack.
    /// All binary tiers associate to the left, including power (VAMS-2023
    /// section 4.2.2). Equal precedence continues this loop. Only a tighter
    /// operator can extend the right operand.
    fn parse_binary(&mut self, minimum: u8) -> Result<Expression, ParseError> {
        enum Infix {
            Binary(BinaryOp),
            Negated(BinaryOp),
            Xnor,
            ArithmeticShiftRight,
            Equality { negate: bool, wildcard: bool },
        }
        use Infix::Binary;
        use TokenKind as T;

        const RELATIONAL: u8 = 7;
        let start = self.current_span();
        let mut left = self.parse_unary()?;
        loop {
            if minimum <= RELATIONAL && self.match_inside() {
                self.expect(T::LBrace)?;
                let items = self.parse_value_list(true)?;
                self.expect(T::RBrace)?;
                left = Expression::Digital(DigitalExpr::Inside(InsideExpr {
                    value: Box::new(left),
                    items,
                    span: start.extend(self.previous_span()),
                }));
                continue;
            }
            let kind = self.current().kind;
            let (precedence, op) = match kind {
                T::Or => (1, Binary(BinaryOp::Or)),
                T::And => (2, Binary(BinaryOp::And)),
                T::BitOr => (3, Binary(BinaryOp::BitOr)),
                T::BitXor => (4, Binary(BinaryOp::BitXor)),
                T::BitXnor => (4, Infix::Xnor),
                T::BitAnd => (5, Binary(BinaryOp::BitAnd)),
                T::BitNot => {
                    let Some(next) = self
                        .tokens
                        .get(self.pos + 1)
                        .filter(|token| self.current_span().end == token.span.start)
                    else {
                        break;
                    };
                    // Icarus groups binary NOR with XOR and binary NAND
                    // with AND. Both are left associative.
                    let (precedence, op, name) = match next.kind {
                        T::BitAnd => (5, BinaryOp::BitAnd, "NAND"),
                        T::BitOr => (4, BinaryOp::BitOr, "NOR"),
                        _ => break,
                    };
                    if !self.icarus_extensions || self.language == SourceLanguage::VerilogAms {
                        return Err(self.error(ParseErrorKind::Expected {
                            expected: "a standard binary operator".into(),
                            found: format!("binary {name} (requires Icarus extensions)"),
                        }));
                    }
                    (precedence, Infix::Negated(op))
                }
                T::Eq => (6, Binary(BinaryOp::Eq)),
                T::Ne => (6, Binary(BinaryOp::Ne)),
                T::CaseEq | T::CaseNe | T::WildcardEq | T::WildcardNe => (
                    6,
                    Infix::Equality {
                        negate: matches!(kind, T::CaseNe | T::WildcardNe),
                        wildcard: matches!(kind, T::WildcardEq | T::WildcardNe),
                    },
                ),
                T::Lt => (RELATIONAL, Binary(BinaryOp::Lt)),
                T::Le => (RELATIONAL, Binary(BinaryOp::Le)),
                T::Gt => (RELATIONAL, Binary(BinaryOp::Gt)),
                T::Ge => (RELATIONAL, Binary(BinaryOp::Ge)),
                T::Shl => (8, Binary(BinaryOp::Shl)),
                T::Shr => (8, Binary(BinaryOp::Shr)),
                T::ArithShr => (8, Infix::ArithmeticShiftRight),
                // The bracket owns the +: or -: of an indexed part select.
                T::Plus | T::Minus if self.indexed_part_select_follows().is_some() => break,
                T::Plus => (9, Binary(BinaryOp::Add)),
                T::Minus => (9, Binary(BinaryOp::Sub)),
                // The closing *) of an attribute follows its final value.
                T::Star if !self.peek_is(T::RParen) => (10, Binary(BinaryOp::Mul)),
                T::Slash => (10, Binary(BinaryOp::Div)),
                T::Percent => (10, Binary(BinaryOp::Mod)),
                T::StarStar => (11, Binary(BinaryOp::Pow)),
                _ => break,
            };
            if precedence < minimum {
                break;
            }
            if matches!(op, Infix::Negated(_)) {
                self.advance();
            }
            self.advance();
            self.operator_attributes()?;
            let right = Box::new(self.parse_binary(precedence + 1)?);
            let span = start.extend(self.previous_span());
            let lhs = Box::new(left);
            left = match op {
                Binary(op) => Expression::Binary(BinaryExpr {
                    op,
                    left: lhs,
                    right,
                    span,
                }),
                Infix::Negated(op) => Expression::Unary(UnaryExpr {
                    op: UnaryOp::BitNot,
                    operand: Box::new(Expression::Binary(BinaryExpr {
                        op,
                        left: lhs,
                        right,
                        span,
                    })),
                    span,
                }),
                Infix::Xnor => Expression::Digital(DigitalExpr::Xnor(XnorExpr {
                    left: lhs,
                    right,
                    span,
                })),
                // Keep the digital fill rule out of continuous-domain shifts.
                Infix::ArithmeticShiftRight => {
                    Expression::Digital(DigitalExpr::ArithmeticShiftRight(ArithmeticShiftExpr {
                        left: lhs,
                        right,
                        span,
                    }))
                }
                Infix::Equality { negate, wildcard } => {
                    let expr = CaseEqualityExpr {
                        left: lhs,
                        right,
                        negate,
                        span,
                    };
                    Expression::Digital(if wildcard {
                        DigitalExpr::WildcardEquality(expr)
                    } else {
                        DigitalExpr::CaseEquality(expr)
                    })
                }
            };
        }
        Ok(left)
    }

    /// Parse unary (`-` `+` `!` `~`) and the reduction operators.
    fn parse_unary(&mut self) -> Result<Expression, ParseError> {
        // An operand may carry attributes after its operator (IEEE 1364-2005
        // A.8.3: `a + (* name *) b`). No expression begins with `(*`, and
        // none of the attributes the standards define applies to an operand.
        if self.check(TokenKind::LParen) && self.peek_is(TokenKind::Star) {
            self.parse_attributes()?;
        }
        let start = self.current_span();

        let sv = self.language == SourceLanguage::SystemVerilog;
        if sv && self.step_operator_follows() {
            let step = ExpressionStep {
                prefix: true,
                increment: self.check(TokenKind::Plus),
            };
            self.advance();
            self.advance();
            let operand = self.parse_digital_lvalue()?.read_expression();
            return Ok(step.apply(operand, start.extend(self.previous_span())));
        }

        if let Some(op) = self.reduction_operator() {
            self.operator_attributes()?;
            self.reject_unary_operand()?;
            let operand = self.parse_unary()?;
            return Ok(Expression::Digital(DigitalExpr::Reduction(ReductionExpr {
                op,
                operand: Box::new(operand),
                span: start.extend(self.previous_span()),
            })));
        }

        let op = match self.current().kind {
            TokenKind::Minus => {
                self.advance();
                Some(UnaryOp::Neg)
            }
            TokenKind::Plus => {
                self.advance();
                Some(UnaryOp::Pos)
            }
            TokenKind::Not => {
                self.advance();
                Some(UnaryOp::Not)
            }
            TokenKind::BitNot => {
                self.advance();
                Some(UnaryOp::BitNot)
            }
            _ => None,
        };

        if let Some(op) = op {
            self.operator_attributes()?;
            self.reject_unary_operand()?;
            let operand = self.parse_unary()?;
            return Ok(Expression::Unary(UnaryExpr {
                op,
                operand: Box::new(operand),
                span: start.extend(self.previous_span()),
            }));
        }

        let operand = self.parse_primary()?;
        if sv && self.step_operator_follows() {
            let step = ExpressionStep {
                prefix: false,
                increment: self.check(TokenKind::Plus),
            };
            self.advance();
            self.advance();
            return Ok(step.apply(operand, start.extend(self.previous_span())));
        }
        Ok(operand)
    }

    /// The operand of a unary operator is a primary (IEEE 1364-2005 A.8.3:
    /// `unary_operator { attribute_instance } primary`), so a reduction
    /// cannot follow one: `~ |a` is written `~(|a)`, and `~|a` is one
    /// operator.
    ///
    /// A stacked negation (`- -x`, `!!x`) is held to the same production by
    /// the standard but still read: compact models write one through a macro
    /// (EKV 2.6's `` -`NOT_GIVEN `` with `` `NOT_GIVEN `` = `-1.0e21`), and
    /// Verilog-A compilers read it as the nested negation it spells.
    fn reject_unary_operand(&self) -> Result<(), ParseError> {
        let reduction = match self.current().kind {
            TokenKind::BitAnd | TokenKind::BitOr | TokenKind::BitXor | TokenKind::BitXnor => true,
            TokenKind::BitNot => self.tokens.get(self.pos + 1).is_some_and(|next| {
                next.span.start == self.current().span.end
                    && matches!(next.kind, TokenKind::BitAnd | TokenKind::BitOr)
            }),
            _ => false,
        };
        if !reduction {
            return Ok(());
        }
        Err(ParseError::new(
            ParseErrorKind::Expected {
                expected: "a primary as the operand of a unary operator (IEEE 1364-2005 A.8.3); \
                           parenthesize the reduction"
                    .to_string(),
                found: self.current().describe(),
            },
            self.current_span(),
        ))
    }

    /// Consume a reduction operator if one opens the expression under the
    /// cursor, IEEE 1364-2005 section 5.1.10.
    ///
    /// Every one of these spellings is also a *binary* operator, so the
    /// distinction is entirely positional: a reduction is what the token is
    /// when nothing precedes it that could be a left operand. That is exactly
    /// the position this function is called from — the head of a unary
    /// expression — so no lookahead is needed, and the binary tiers above never
    /// reach here with an operand pending.
    ///
    /// `~&` and `~|` stay two tokens and are recognized as a pair here rather
    /// than munched in the lexer, because `~` is also the bitwise negation of
    /// section 5.1.9 and the lexer has no idea whether it is in a unary
    /// position. Reading the pair here is unambiguous *and* harmless: in a
    /// unary position `&` has no reading but a reduction, so `~&a` can only be
    /// reduction NAND — and `~(&a)`, the reading that would result from not
    /// pairing them, is the same one-bit value by section 5.1.10's own
    /// definition of the operator.
    fn reduction_operator(&mut self) -> Option<ReductionOp> {
        let op = match self.current().kind {
            TokenKind::BitAnd => ReductionOp::And,
            TokenKind::BitOr => ReductionOp::Or,
            TokenKind::BitXor => ReductionOp::Xor,
            // `~^` and `^~` both lex to one token, so reduction XNOR needs no
            // pair.
            TokenKind::BitXnor => ReductionOp::Xnor,
            // The pair is one operator only as one token would be, with
            // nothing between its characters (IEEE 1364-2005 section 3.1).
            TokenKind::BitNot => match self
                .tokens
                .get(self.pos + 1)
                .filter(|token| token.span.start == self.current().span.end)
                .map(|token| token.kind)
            {
                Some(TokenKind::BitAnd) => {
                    self.advance();
                    ReductionOp::Nand
                }
                Some(TokenKind::BitOr) => {
                    self.advance();
                    ReductionOp::Nor
                }
                _ => return None,
            },
            _ => return None,
        };
        self.advance();
        Some(op)
    }

    fn parse_four_state_literal(&mut self) -> Result<Expression, ParseError> {
        let span = self.current_span();
        let text = self.current().text.clone().unwrap_or_default();
        let value = crate::four_state::decode(&text)
            .map_err(|message| ParseError::new(ParseErrorKind::InvalidNumber(message), span))?;
        self.advance();
        Ok(Expression::Digital(DigitalExpr::FourState(FourStateLit {
            value,
            span,
        })))
    }

    /// Parse primary expression
    fn parse_cast_operand(&mut self, start: Span) -> Result<(Box<Expression>, Span), ParseError> {
        self.expect(TokenKind::CastQuote)?;
        self.expect(TokenKind::LParen)?;
        let operand = Box::new(self.parse_expression()?);
        let end = self.expect(TokenKind::RParen)?.span;
        Ok((operand, start.extend(end)))
    }

    fn parse_primary(&mut self) -> Result<Expression, ParseError> {
        use IntegralCastTarget as Target;
        let start = self.current_span();
        // A real cast converts the self-determined value of its operand.
        // In particular, it does not narrow wide integers through $itor.
        if self.peek_is(TokenKind::CastQuote)
            && (self.check(TokenKind::Real) || self.digital_keyword_is("realtime"))
        {
            self.advance();
            let (operand, span) = self.parse_cast_operand(start)?;
            return Ok(Expression::Unary(UnaryExpr {
                op: UnaryOp::ToReal,
                operand,
                span,
            }));
        }
        let qualifier = self
            .tokens
            .get(self.pos + 1)
            .is_some_and(|token| matches!(token.kind, TokenKind::Signed | TokenKind::Unsigned))
            && self
                .tokens
                .get(self.pos + 2)
                .is_some_and(|token| token.kind == TokenKind::CastQuote);
        let pattern = self.language == SourceLanguage::SystemVerilog
            && self.peek_is(TokenKind::AssignmentPatternStart);
        let builtin = if pattern || self.peek_is(TokenKind::CastQuote) || qualifier {
            match self.current().kind {
                TokenKind::Signed if !qualifier => Some(Target::Signing(true)),
                TokenKind::Unsigned if !qualifier => Some(Target::Signing(false)),
                TokenKind::Integer => Some(Target::Integer),
                TokenKind::Reg => Some(Target::Integral(SvIntegralType::Logic)),
                TokenKind::AmsDigital if self.digital_keyword_is("time") => Some(Target::Time),
                _ => self.sv_integral().map(Target::Integral),
            }
        } else {
            None
        };
        let (target, signing) = if let Some(target) = builtin {
            self.advance();
            (target, qualifier.then(|| self.parse_signedness()))
        } else {
            let atom = self.parse_primary_atom()?;
            let typed_pattern = self.language == SourceLanguage::SystemVerilog
                && self.check(TokenKind::AssignmentPatternStart)
                && matches!(atom, Expression::Identifier(_));
            if !typed_pattern && !self.check(TokenKind::CastQuote) {
                return Ok(atom);
            }
            self.named_cast |= matches!(atom, Expression::Identifier(_));
            (Target::Width(Box::new(atom)), None)
        };
        let (operand, span) = if self.check(TokenKind::AssignmentPatternStart) {
            let operand = Box::new(self.parse_primary_atom()?);
            let span = start.extend(operand.span());
            (operand, span)
        } else {
            self.parse_cast_operand(start)?
        };
        self.pattern_cast |= assignment_pattern(&operand);
        Ok(Expression::Digital(DigitalExpr::IntegralCast(
            IntegralCastExpr {
                target,
                signing,
                operand,
                span,
            },
        )))
    }

    fn parse_primary_atom(&mut self) -> Result<Expression, ParseError> {
        let start = self.current_span();
        match self.current().kind {
            TokenKind::TimeLiteral => self.time_literal(),
            TokenKind::IntegerLiteral | TokenKind::RealLiteral => {
                let text = self.current().text.clone().unwrap_or_default();
                let span = start.extend(self.current_span());
                let value = match parse_number(&text) {
                    Ok(value) => value,
                    // Preserve the exact packed value when the scalar numeric
                    // representation cannot carry it. Analog lowering still
                    // checks whether that representation is legal in its domain.
                    Err(_) if self.check(TokenKind::IntegerLiteral) && text.contains('\'') => {
                        return self.parse_four_state_literal();
                    }
                    Err(message) => {
                        return Err(ParseError::new(
                            ParseErrorKind::InvalidNumber(message),
                            span,
                        ));
                    }
                };
                self.advance();
                Ok(Expression::Number(NumberLit {
                    value,
                    raw: text.into(),
                    span: start.extend(self.previous_span()),
                }))
            }
            TokenKind::FourStateLiteral => self.parse_four_state_literal(),
            TokenKind::StringLiteral => {
                let text = self.current().text.clone().unwrap_or_default();
                self.advance();
                Ok(Expression::StringLit(StringLit {
                    value: text.into(),
                    span: start.extend(self.previous_span()),
                }))
            }
            TokenKind::SystemIdentifier if !self.is_root_reference() && !self.at_unit_scope() => {
                let name: SmolStr = self.current().text.clone().unwrap_or_default().into();
                self.advance();
                if name == "$bits" || ArrayQuery::from_name(&name).is_some() {
                    return self.parse_type_query(name, start);
                }
                if self.language != SourceLanguage::SystemVerilog
                    && matches!(name.as_str(), "$shortrealtobits" | "$bitstoshortreal")
                {
                    return Err(ParseError::new(
                        ParseErrorKind::UnsupportedConstruct {
                            context: "SystemVerilog shortreal conversion".into(),
                            found: name.to_string(),
                        },
                        start,
                    ));
                }
                if self.language != SourceLanguage::SystemVerilog
                    && crate::canonical_ir::digital_value::BitQuery::from_name(&name).is_some()
                {
                    return Err(ParseError::new(
                        ParseErrorKind::UnsupportedConstruct {
                            context: "SystemVerilog bit vector query".into(),
                            found: name.to_string(),
                        },
                        start,
                    ));
                }

                let args = if self.check(TokenKind::LParen) {
                    self.parse_arg_list()?
                } else {
                    Vec::new()
                };

                Ok(Expression::SystemFunction(SystemFunction {
                    name,
                    args,
                    span: start.extend(self.previous_span()),
                }))
            }
            TokenKind::Identifier | TokenKind::EscapedIdentifier | TokenKind::SystemIdentifier => {
                // `drivers.size()` on a dynamic-array argument is the array
                // query `$size(drivers)` (IEEE 1800-2017 sections 7.5.2 and
                // 20.7), which is how a nettype's resolution function asks
                // how many drivers the net has. Caught before the name is
                // read, because `drivers.size` otherwise reads as a
                // hierarchical reference to a `size` of a scope `drivers`.
                if let Some(array) = self.dynamic_array_size_follows() {
                    for _ in 0..4 {
                        self.advance();
                    }
                    self.expect(TokenKind::RParen)?;
                    let span = start.extend(self.previous_span());
                    return Ok(Expression::SystemFunction(SystemFunction {
                        name: "$size".into(),
                        args: vec![Expression::Identifier(Identifier {
                            name: array,
                            span: start,
                        })],
                        span,
                    }));
                }
                if let Some(reference) = self.parse_nature_attribute_reference() {
                    return Ok(reference);
                }
                if let Some(call) = self.parse_string_method_call()? {
                    return Ok(call);
                }
                let name = self.parse_reference_name("identifier")?;
                // IEEE 1364-2005 A.8.2: attributes may stand between a
                // function's name and its arguments; they carry no meaning
                // here.
                if self.check(TokenKind::LParen) && self.peek_is(TokenKind::Star) {
                    self.parse_attributes()?;
                }

                // Check if it's a function call or branch access
                if self.check(TokenKind::LParen) {
                    if name == "V" || name == "I" || self.peek_is(TokenKind::Lt) {
                        // Branch access
                        self.expect(TokenKind::LParen)?;
                        if self.match_token(TokenKind::Lt) {
                            let (branch, index) = self.parse_port_branch_operand()?;
                            self.expect(TokenKind::Gt)?;
                            self.expect(TokenKind::RParen)?;
                            return Ok(Expression::BranchAccess(BranchAccess::Branch {
                                access: name,
                                kind: None,
                                name: branch,
                                index,
                                span: start.extend(self.previous_span()),
                            }));
                        }

                        let (pos, pos_indices) = self.parse_node_operand()?;
                        let (neg, neg_indices) = if self.match_token(TokenKind::Comma) {
                            let (name, index) = self.parse_node_operand()?;
                            (Some(name), index)
                        } else {
                            (None, Vec::new())
                        };
                        self.expect(TokenKind::RParen)?;
                        return Ok(Expression::BranchAccess(BranchAccess::Nodes {
                            pos_indices,
                            neg_indices,
                            access: name,
                            kind: None,
                            pos,
                            neg,
                            span: start.extend(self.previous_span()),
                        }));
                    }

                    // Regular function call
                    let args = self.parse_routine_actuals(start)?;
                    return Ok(Expression::Call(CallExpr {
                        resolved_builtin: false,
                        name,
                        args,
                        span: start.extend(self.previous_span()),
                    }));
                }

                let name = self.parameter_scopes.resolve(name);
                // Array element access `arr[index]`, or — in the discrete
                // subset — a constant part-select `bus[msb:lsb]`. A
                // consecutive repetition [*N] belongs to the property.
                if self.check(TokenKind::LBracket) && !self.peek_is(TokenKind::Star) {
                    self.advance();
                    let index = self.parse_expression()?;
                    if let Some((ascending, width)) = self.parse_indexed_part_width()? {
                        return Ok(Expression::Digital(DigitalExpr::IndexedPartSelect(
                            IndexedPartSelectExpr {
                                member: None,
                                name,
                                indices: Vec::new(),
                                base: Box::new(index),
                                width: Box::new(width),
                                ascending,
                                span: start.extend(self.previous_span()),
                            },
                        )));
                    }
                    if self.match_token(TokenKind::Colon) {
                        let lsb = self.parse_expression()?;
                        self.expect(TokenKind::RBracket)?;
                        return Ok(Expression::Digital(DigitalExpr::PartSelect(
                            PartSelectExpr {
                                name,
                                msb: Box::new(index),
                                lsb: Box::new(lsb),
                                span: start.extend(self.previous_span()),
                            },
                        )));
                    }
                    self.expect(TokenKind::RBracket)?;
                    if self.check(TokenKind::LBracket) && !self.peek_is(TokenKind::Star) {
                        return Ok(Expression::Digital(
                            match self.parse_array_packed_select(name, index, start)? {
                                digital::PackedSelection::Array(select) => {
                                    DigitalExpr::ArraySelect(select)
                                }
                                digital::PackedSelection::Indexed(select) => {
                                    DigitalExpr::IndexedPartSelect(select)
                                }
                            },
                        ));
                    }
                    return Ok(Expression::ArrayAccess(ArrayAccessExpr {
                        normalized: false,
                        packed: None,
                        discrete_validity: None,
                        array: name,
                        index: Box::new(index),
                        span: start.extend(self.previous_span()),
                    }));
                }

                Ok(Expression::Identifier(Identifier {
                    name,
                    span: start.extend(self.previous_span()),
                }))
            }
            // `( mintypmax_expression )` (IEEE 1364-2005 A.8.4).
            TokenKind::LParen => {
                self.advance();
                let expr = self.parse_mintypmax_expression()?;
                self.expect(TokenKind::RParen)?;
                Ok(expr)
            }
            TokenKind::LBrace | TokenKind::AssignmentPatternStart => {
                let assignment_pattern = self.check(TokenKind::AssignmentPatternStart);
                self.advance();
                let (elements, keys) = if assignment_pattern
                    && self.language == SourceLanguage::SystemVerilog
                    && self.peek_is(TokenKind::Colon)
                {
                    self.parse_field_pattern()?
                } else {
                    (self.parse_array_literal_elements()?, None)
                };
                Ok(Expression::ArrayLiteral(ArrayLiteralExpr {
                    elements,
                    keys,
                    assignment_pattern,
                    span: start.extend(self.previous_span()),
                }))
            }
            // A reserved digital keyword is never an identifier, so an
            // expression that reaches for one is naming a construct this
            // compiler does not have (`x = time;`), not a variable.
            TokenKind::AmsDigital => Err(self.unsupported_ams_construct()),
            // Handle keywords used as identifiers (e.g., 'voltage' as a variable name)
            _ if self.current().kind.is_keyword() => {
                let name = self.current().text.clone().unwrap_or_else(|| {
                    self.current().kind.spelling().trim_matches('\'').to_owned()
                });
                self.advance();

                // Check if it's a function call
                if self.check(TokenKind::LParen) {
                    let args = self.parse_routine_actuals(start)?;
                    return Ok(Expression::Call(CallExpr {
                        resolved_builtin: false,
                        name: name.into(),
                        args,
                        span: start.extend(self.previous_span()),
                    }));
                }

                Ok(Expression::Identifier(Identifier {
                    name: name.into(),
                    span: start.extend(self.previous_span()),
                }))
            }
            _ => Err(self.error(ParseErrorKind::InvalidExpression)),
        }
    }

    /// Parse the non-empty contents of a concatenation, assignment pattern, or
    /// replication body.  Replication is retained recursively and is never
    /// expanded here.
    fn parse_array_literal_elements(&mut self) -> Result<Vec<ArrayLiteralElement>, ParseError> {
        if self.check(TokenKind::RBrace) {
            return Err(ParseError::expected(
                "one or more brace elements",
                self.current().describe(),
                self.current_span(),
            ));
        }

        let mut elements = Vec::new();
        loop {
            let start = self.current_span();
            let expression = self.parse_expression()?;
            let element = if self.match_token(TokenKind::LBrace) {
                let repeated = self.parse_array_literal_elements()?;
                ArrayLiteralElement::Replication(ReplicationExpr {
                    count: Box::new(expression),
                    elements: repeated,
                    span: start.extend(self.previous_span()),
                })
            } else {
                ArrayLiteralElement::Value(expression)
            };
            elements.push(element);

            if !self.match_token(TokenKind::Comma) {
                break;
            }
            if self.check(TokenKind::RBrace) {
                return Err(ParseError::expected(
                    "brace element after comma",
                    self.current().describe(),
                    self.current_span(),
                ));
            }
        }
        self.expect(TokenKind::RBrace)?;
        Ok(elements)
    }

    /// Parse argument list
    fn parse_arg_list(&mut self) -> Result<Vec<Expression>, ParseError> {
        self.expect(TokenKind::LParen)?;
        let mut args = Vec::new();

        if !self.check(TokenKind::RParen) {
            loop {
                if self.check(TokenKind::Comma) {
                    args.push(Expression::NullArgument(self.current_span()));
                } else {
                    args.push(self.parse_expression()?);
                }
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
                if self.check(TokenKind::RParen) {
                    args.push(Expression::NullArgument(self.current_span()));
                    break;
                }
            }
        }

        self.expect(TokenKind::RParen)?;
        Ok(args)
    }

    // Discipline and nature parsing

    /// Parse discipline definition
    fn parse_discipline(&mut self) -> Result<DisciplineDef, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'discipline'

        let name = self.expect_identifier("discipline name")?;
        // Standard headers terminate the discipline name with a semicolon;
        // retain compatibility with older headers that omit it.
        self.match_token(TokenKind::Semicolon);
        let mut potential = None;
        let mut flow = None;
        let mut domain = None;
        let mut overrides = Vec::new();

        while !self.check(TokenKind::Enddiscipline) && !self.at_end() {
            if (self.check(TokenKind::Potential) || self.check(TokenKind::Flow))
                && self.peek_is(TokenKind::Dot)
            {
                let start = self.current_span();
                let flow = self.check(TokenKind::Flow);
                self.advance();
                self.advance();
                let attribute = self.nature_attribute_name()?;
                self.expect(TokenKind::Assign_)?;
                let value = self.parse_expression()?;
                self.expect(TokenKind::Semicolon)?;
                overrides.push(NatureOverride {
                    flow,
                    attribute,
                    value,
                    span: start.extend(self.previous_span()),
                });
            } else if self.match_token(TokenKind::Potential) {
                potential = Some(self.expect_identifier("potential nature")?.into());
                self.expect(TokenKind::Semicolon)?;
            } else if self.match_token(TokenKind::Flow) {
                flow = Some(self.expect_identifier("flow nature")?.into());
                self.expect(TokenKind::Semicolon)?;
            } else if self.match_token(TokenKind::Domain) {
                if self.match_token(TokenKind::Continuous) {
                    domain = Some(DomainKind::Continuous);
                } else if self.match_token(TokenKind::Discrete) {
                    domain = Some(DomainKind::Discrete);
                }
                self.expect(TokenKind::Semicolon)?;
            } else {
                return Err(self.unsupported_current("discipline property"));
            }
        }

        self.expect(TokenKind::Enddiscipline)?;
        Ok(DisciplineDef {
            name: name.into(),
            potential,
            flow,
            domain,
            overrides,
            span: start.extend(self.previous_span()),
        })
    }

    /// The name of a nature attribute: a predefined one, which the lexer
    /// reads as a keyword, or any other identifier.
    fn nature_attribute_name(&mut self) -> Result<SmolStr, ParseError> {
        let name = match self.current().kind {
            TokenKind::Abstol => "abstol".into(),
            TokenKind::Units => "units".into(),
            TokenKind::Access => "access".into(),
            TokenKind::Idt_Nature => "idt_nature".into(),
            TokenKind::Ddt_Nature => "ddt_nature".into(),
            _ => return Ok(self.expect_identifier("nature attribute")?.into()),
        };
        self.advance();
        Ok(name)
    }

    /// Parse nature definition
    fn parse_nature(&mut self) -> Result<NatureDef, ParseError> {
        let start = self.current_span();
        self.advance(); // consume 'nature'

        let name = self.expect_identifier("nature name")?;
        let mut base = None;
        let mut access_fn = None;
        let mut units = None;
        let mut abstol = None;
        let mut idt_nature = None;
        let mut ddt_nature = None;
        let mut attributes = Vec::new();

        // Optional base nature: nature Voltage : base_nature
        if self.match_token(TokenKind::Colon) {
            base = Some(self.expect_identifier("base nature")?.into());
        }

        // The semicolon after the nature name is optional (pre-LRM-2.2
        // headers like the EKV2.6 distribution omit it)
        self.match_token(TokenKind::Semicolon);

        while !self.check(TokenKind::Endnature) && !self.at_end() {
            if self.match_token(TokenKind::Access) {
                self.expect(TokenKind::Assign_)?;
                access_fn = Some(self.expect_identifier("access function")?.into());
                self.expect(TokenKind::Semicolon)?;
            } else if self.match_token(TokenKind::Units) {
                self.expect(TokenKind::Assign_)?;
                if let TokenKind::StringLiteral = self.current().kind {
                    units = self.current().text.clone().map(|s| s.into());
                    self.advance();
                }
                self.expect(TokenKind::Semicolon)?;
            } else if self.match_token(TokenKind::Abstol) {
                self.expect(TokenKind::Assign_)?;
                abstol = Some(self.parse_expression()?);
                self.expect(TokenKind::Semicolon)?;
            } else if self.match_token(TokenKind::Idt_Nature) {
                self.expect(TokenKind::Assign_)?;
                idt_nature = Some(self.expect_identifier("idt_nature")?.into());
                self.expect(TokenKind::Semicolon)?;
            } else if self.match_token(TokenKind::Ddt_Nature) {
                self.expect(TokenKind::Assign_)?;
                ddt_nature = Some(self.expect_identifier("ddt_nature")?.into());
                self.expect(TokenKind::Semicolon)?;
            } else if self.check(TokenKind::Identifier) && self.peek_is(TokenKind::Assign_) {
                let name = self.nature_attribute_name()?;
                self.expect(TokenKind::Assign_)?;
                attributes.push((name, self.parse_expression()?));
                self.expect(TokenKind::Semicolon)?;
            } else {
                return Err(self.unsupported_current("nature property"));
            }
        }

        self.expect(TokenKind::Endnature)?;
        Ok(NatureDef {
            name: name.into(),
            base,
            access: access_fn,
            units,
            abstol,
            idt_nature,
            ddt_nature,
            attributes,
            span: start.extend(self.previous_span()),
        })
    }

    // Helper methods

    fn current(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or(&self.tokens[self.tokens.len() - 1])
    }

    fn current_span(&self) -> Span {
        self.current().span
    }

    fn previous_span(&self) -> Span {
        if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            self.current_span()
        }
    }

    fn at_end(&self) -> bool {
        self.current().kind == TokenKind::Eof
    }

    fn advance(&mut self) -> &Token {
        if !self.at_end() {
            self.pos += 1;
        }
        &self.tokens[self.pos - 1]
    }

    fn check(&self, kind: TokenKind) -> bool {
        self.current().kind == kind
    }

    fn match_token(&mut self, kind: TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: TokenKind) -> Result<&Token, ParseError> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            Err(ParseError::expected(
                kind.spelling(),
                self.current().describe(),
                self.current_span(),
            ))
        }
    }

    /// A variable's name: an identifier, or a keyword this compiler reads as
    /// a name, but not a word that declares a module, a port or a type.
    fn expect_variable_name(&mut self) -> Result<String, ParseError> {
        let token = self.current();
        let declares = matches!(
            token.kind,
            TokenKind::Module
                | TokenKind::Macromodule
                | TokenKind::Endmodule
                | TokenKind::Input
                | TokenKind::Output
                | TokenKind::Inout
                | TokenKind::Real
                | TokenKind::Integer
                | TokenKind::String
                | TokenKind::Genvar
                | TokenKind::Parameter
                | TokenKind::Localparam
                | TokenKind::Aliasparam
                | TokenKind::Discipline
                | TokenKind::Enddiscipline
                | TokenKind::Nature
                | TokenKind::Endnature
        );
        if declares {
            let word = token.text.clone().unwrap_or_default();
            return Err(ParseError::expected(
                "variable name".to_string(),
                format!("reserved word `{word}`"),
                self.current_span(),
            ));
        }
        self.expect_identifier("variable name")
    }

    fn expect_identifier(&mut self, context: &str) -> Result<String, ParseError> {
        if matches!(
            self.current().kind,
            TokenKind::Identifier | TokenKind::EscapedIdentifier
        ) {
            let mut text = self.current().text.clone().unwrap_or_default();
            if self.current().kind == TokenKind::EscapedIdentifier {
                text = text.strip_prefix('\\').unwrap_or(&text).to_owned();
                if text.ends_with(']') && text.contains('[') {
                    self.escaped_cell_names.insert(text.as_str().into());
                }
                // These spellings need a structured branch-terminal identity;
                // accepting them as existing labels would change connectivity.
                // IEEE 1364 standalone units have no analog branch labels.
                if text == "0"
                    || (text.contains(',') && self.language != SourceLanguage::Verilog2005)
                {
                    return Err(self.unsupported_current("escaped ground or comma-bearing identifier requires structured branch labels"));
                }
            }
            self.advance();
            Ok(text)
        } else if self.current().kind.is_keyword() {
            // Allow keywords as identifiers - use preserved text from lexer
            let text = self.current().text.clone().unwrap_or_else(|| {
                // Fallback to formatting kind name if text not preserved
                self.current().kind.spelling().trim_matches('\'').to_owned()
            });
            self.advance();
            Ok(text)
        } else if self.current().kind == TokenKind::AmsDigital {
            // A reserved digital keyword is not available as a name, so
            // `real time;` names the 1364 type rather than declaring a
            // variable. Say which keyword instead of reporting the token kind.
            Err(self.unsupported_ams_construct())
        } else if let Some(word) = Self::reserved_digital_word(self.current().kind) {
            Err(ParseError::expected(
                context.to_string(),
                format!("reserved word `{word}`"),
                self.current_span(),
            ))
        } else {
            Err(ParseError::expected(
                context.to_string(),
                self.current().describe(),
                self.current_span(),
            ))
        }
    }

    fn unsupported_current(&self, context: &str) -> ParseError {
        let found = self
            .current()
            .text
            .clone()
            .unwrap_or_else(|| self.current().kind.spelling().to_owned());
        ParseError::new(
            ParseErrorKind::UnsupportedConstruct {
                context: context.to_string(),
                found,
            },
            self.current_span(),
        )
    }

    /// Refuse the generate keyword under the cursor without parsing its body.
    ///
    /// The body of an unsupported region carries no meaning for this compiler,
    /// so consuming it would only move the reported position away from the
    /// construct the author has to remove.
    fn unsupported_generate(&self) -> ParseError {
        let keyword = self
            .current()
            .text
            .clone()
            .unwrap_or_else(|| self.current().kind.spelling().trim_matches('\'').to_owned());
        ParseError::new(
            ParseErrorKind::UnsupportedGenerate { keyword },
            self.current_span(),
        )
    }

    /// Refuse the Verilog-AMS digital keyword under the cursor by name.
    ///
    /// Like [`Self::unsupported_generate`], the construct's body is left
    /// unconsumed: it carries no meaning for this compiler, so skipping it
    /// would only move the reported position away from the keyword the author
    /// has to remove.
    fn unsupported_ams_construct(&self) -> ParseError {
        let keyword = self
            .current()
            .text
            .clone()
            .unwrap_or_else(|| self.current().kind.spelling().trim_matches('\'').to_owned());
        ParseError::new(
            ParseErrorKind::UnsupportedAmsConstruct { keyword },
            self.current_span(),
        )
    }

    /// Whether the token opens a discrete-domain construct.
    ///
    /// Used at the two positions where such a construct has no production:
    /// file scope, and inside an `analog` block. A keyword listed here that
    /// *does* have a module-item production (`wire`, `reg`, `assign`,
    /// `always`, `initial`) is matched by that production first, so it is only
    /// refused where a digital construct genuinely cannot appear.
    ///
    /// [`TokenKind::AmsDigital`] covers the keywords reserved solely to be
    /// refused. The rest already had token kinds but no production, so they
    /// reached the generic "unsupported module item" error; naming the
    /// construct is strictly better and changes no accepted source.
    const fn is_digital_construct_keyword(kind: TokenKind) -> bool {
        matches!(
            kind,
            TokenKind::AmsDigital
                | TokenKind::Always
                | TokenKind::Assign
                | TokenKind::Casex
                | TokenKind::Casez
                | TokenKind::Connectmodule
                | TokenKind::Deassign
                | TokenKind::Endspecify
                | TokenKind::Endtask
                | TokenKind::Force
                | TokenKind::Fork
                | TokenKind::Initial
                | TokenKind::Join
                | TokenKind::Reg
                | TokenKind::Release
                | TokenKind::Specify
                | TokenKind::Task
                | TokenKind::Wire
                | TokenKind::Wreal
        )
    }

    /// The source spelling of a reserved word that this compiler will not
    /// accept as an identifier.
    ///
    /// `reg` and `always` were refused outright before the digital grammar
    /// existed, so neither has ever been usable as a name and reserving them
    /// retracts no identifier space. Saying "reserved word" beats reporting a
    /// token-kind name at a position that wanted an identifier.
    const fn reserved_digital_word(kind: TokenKind) -> Option<&'static str> {
        match kind {
            TokenKind::Reg => Some("reg"),
            TokenKind::Always => Some("always"),
            // `wreal` and its resolved spellings were `AmsDigital` refusals
            // before section 3.7 had a production, so none of them has ever
            // been usable as a name either.
            TokenKind::Wreal => Some("wreal"),
            _ => None,
        }
    }

    /// Whether the token under the cursor introduces a digital construct in
    /// *statement* position.
    ///
    /// The pre-existing keyword kinds double as identifiers here — an analog
    /// block may legitimately assign to a variable named `force` or `assign`,
    /// which [`Self::parse_assignment_or_contribution`] has always accepted.
    /// So a keyword is read as its construct only when what follows it cannot
    /// begin an assignment or a contribution. `force x = 1;` is the digital
    /// statement; `force = 1;` is a variable named `force`.
    ///
    /// Newly reserved [`TokenKind::AmsDigital`] keywords have no such history
    /// and are always the construct.
    fn is_digital_statement_start(&self) -> bool {
        let kind = self.current().kind;
        if kind == TokenKind::AmsDigital {
            return true;
        }
        if !Self::is_digital_construct_keyword(kind) {
            return false;
        }
        !matches!(
            self.tokens.get(self.pos + 1).map(|t| t.kind),
            Some(
                TokenKind::Assign_
                    | TokenKind::LBracket
                    | TokenKind::Dot
                    | TokenKind::Contribute
                    | TokenKind::Semicolon
            )
        )
    }

    fn expect_branch_endpoint(&mut self, context: &str) -> Result<String, ParseError> {
        if self.check(TokenKind::IntegerLiteral) {
            let text = self.current().text.clone().unwrap_or_default();
            if text == "0" {
                self.advance();
                return Ok(text);
            }
        }
        self.expect_identifier(context)
    }

    /// Whether the cursor spells `+:` (`Some(true)`) or `-:` (`Some(false)`)
    /// with nothing between the two tokens: an indexed part-select's operator
    /// (IEEE 1364-2005 section 5.2.1).
    fn indexed_part_select_follows(&self) -> Option<bool> {
        let current = self.current();
        let next = self.tokens.get(self.pos + 1)?;
        if next.kind != TokenKind::Colon || current.span.end != next.span.start {
            return None;
        }
        match current.kind {
            TokenKind::Plus => Some(true),
            TokenKind::Minus => Some(false),
            _ => None,
        }
    }

    /// After `name[` and the first expression: `+: width]` or `-: width]`,
    /// consumed when present.
    pub(super) fn parse_indexed_part_width(
        &mut self,
    ) -> Result<Option<(bool, Expression)>, ParseError> {
        let Some(ascending) = self.indexed_part_select_follows() else {
            return Ok(None);
        };
        self.advance();
        self.advance();
        let width = self.parse_expression()?;
        self.expect(TokenKind::RBracket)?;
        Ok(Some((ascending, width)))
    }

    /// `a.size()` where `a` is a dynamic-array argument in scope: the
    /// array's own size method (IEEE 1800-2017 section 7.5.2), and not a
    /// call into a scope named `a`, which is what a dotted name otherwise
    /// reads as.
    fn dynamic_array_size_follows(&self) -> Option<SmolStr> {
        let name = self.current().text.as_deref()?;
        if !self.dynamic_arrays.iter().any(|known| known == name) {
            return None;
        }
        let token = |offset: usize| self.tokens.get(self.pos + offset);
        let kind = |offset: usize| token(offset).map(|token| token.kind);
        (kind(1) == Some(TokenKind::Dot)
            && token(2).and_then(|token| token.text.as_deref()) == Some("size")
            && kind(3) == Some(TokenKind::LParen)
            && kind(4) == Some(TokenKind::RParen))
        .then(|| SmolStr::from(name))
    }
    /// Whether the name at the cursor and the parenthesised list after it
    /// are followed by `<+`: a contribution, wherever it is written.
    fn contribution_follows(&self) -> bool {
        let close = self.tokens[self.pos + 1..]
            .iter()
            .scan(0usize, |depth, token| {
                match token.kind {
                    TokenKind::LParen => *depth += 1,
                    TokenKind::RParen => *depth = depth.saturating_sub(1),
                    _ => {}
                }
                Some(*depth)
            })
            .position(|depth| depth == 0);
        close.is_some_and(|close| {
            self.tokens
                .get(self.pos + 2 + close)
                .is_some_and(|token| token.kind == TokenKind::Contribute)
        })
    }

    /// `net.potential.abstol` or `branch.flow.attribute` (LRM 2.4 section
    /// 5.5.3), as the internal call the analyzer folds to the attribute's
    /// value once the net's discipline is known.
    fn parse_nature_attribute_reference(&mut self) -> Option<Expression> {
        let token = |offset: usize| self.tokens.get(self.pos + offset);
        let quantity = match token(2)?.kind {
            TokenKind::Potential => "potential",
            TokenKind::Flow => "flow",
            _ => return None,
        };
        if token(0)?.kind != TokenKind::Identifier
            || token(1)?.kind != TokenKind::Dot
            || token(3)?.kind != TokenKind::Dot
        {
            return None;
        }
        let attribute = token(4)?;
        let attribute_name: SmolStr = match attribute.kind {
            TokenKind::Abstol => "abstol".into(),
            TokenKind::Units => "units".into(),
            TokenKind::Access => "access".into(),
            TokenKind::Idt_Nature => "idt_nature".into(),
            TokenKind::Ddt_Nature => "ddt_nature".into(),
            TokenKind::Identifier => attribute.text.clone()?.into(),
            _ => return None,
        };
        let attribute_span = attribute.span;
        let start = self.current_span();
        let net: SmolStr = self.current().text.clone()?.into();
        for _ in 0..5 {
            self.advance();
        }
        let span = start.extend(self.previous_span());
        Some(Expression::SystemFunction(SystemFunction {
            name: NATURE_ATTRIBUTE_REFERENCE.into(),
            args: vec![
                Expression::Identifier(Identifier {
                    name: net,
                    span: start,
                }),
                Expression::StringLit(StringLit {
                    value: quantity.into(),
                    span,
                }),
                Expression::StringLit(StringLit {
                    value: attribute_name,
                    span: attribute_span,
                }),
            ],
            span,
        }))
    }

    /// `s.len()` or `s.substr(i, j)`, the SystemVerilog string methods
    /// (IEEE 1800-2017 section 6.16), as the internal call the analyzer
    /// lowers once it knows `s` is a string.
    fn parse_string_method_call(&mut self) -> Result<Option<Expression>, ParseError> {
        let token = |offset: usize| self.tokens.get(self.pos + offset);
        let is_method = token(0).is_some_and(|t| t.kind == TokenKind::Identifier)
            && token(1).is_some_and(|t| t.kind == TokenKind::Dot)
            && token(2).is_some_and(|t| {
                t.kind == TokenKind::Identifier
                    && matches!(t.text.as_deref(), Some("len" | "substr"))
            })
            && token(3).is_some_and(|t| t.kind == TokenKind::LParen);
        if !is_method {
            return Ok(None);
        }
        let start = self.current_span();
        let target: SmolStr = self.current().text.clone().unwrap_or_default().into();
        self.advance();
        self.advance();
        let method_span = self.current_span();
        let method: SmolStr = self.current().text.clone().unwrap_or_default().into();
        self.advance();
        self.expect(TokenKind::LParen)?;
        let mut args = vec![
            Expression::Identifier(Identifier {
                name: target,
                span: start,
            }),
            Expression::StringLit(StringLit {
                value: method,
                span: method_span,
            }),
        ];
        if !self.check(TokenKind::RParen) {
            loop {
                args.push(self.parse_expression()?);
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(Some(Expression::SystemFunction(SystemFunction {
            name: STRING_METHOD.into(),
            args,
            span: start.extend(self.previous_span()),
        })))
    }

    fn peek_is(&self, kind: TokenKind) -> bool {
        self.tokens
            .get(self.pos + 1)
            .is_some_and(|t| t.kind == kind)
    }

    fn is_discipline_keyword(&self) -> bool {
        // Only match known discipline keywords - NOT arbitrary identifiers
        // Arbitrary identifiers would be port names, not disciplines
        matches!(
            self.current().kind,
            TokenKind::Electrical | TokenKind::Voltage | TokenKind::Current
        )
    }

    /// Drop a directive the preprocessor left behind, operand and all.
    ///
    /// Only directives that stage does not know reach the parser, and it is
    /// line-oriented about them: everything after the name on a directive's own
    /// line is that directive's operand. The lexer records that extent as the
    /// directive token's span (see `lexer::Lexer::scan_directive`), so the
    /// operand is exactly the run of following tokens that start inside it.
    /// Advancing once instead would leave the operand in the stream —
    /// `` `default_nettype wire `` would drop the directive and then try to
    /// parse `wire` as a top-level item.
    fn skip_directive(&mut self) -> Result<(), ParseError> {
        let directive = self.current_span();
        let name = self.current().text.clone();
        self.advance();
        if name.as_deref() == Some("`unconnected_drive") {
            // Section 19.9: the unconnected input ports of the modules that
            // follow are pulled to the operand's value, which a comment may
            // have pushed onto a later line.
            let operand = (!self.at_end())
                .then(|| self.current().text.clone())
                .flatten();
            self.unconnected_drive = match operand.as_deref() {
                Some("pull0") => Some(false),
                Some("pull1") => Some(true),
                _ => {
                    return Err(self.error(ParseErrorKind::UnexpectedToken(
                        "`unconnected_drive takes `pull0` or `pull1` (IEEE 1364-2005 section \
                         19.9)"
                            .into(),
                    )));
                }
            };
            if self.current_span().start >= directive.end {
                self.advance();
            }
        } else if name.as_deref() == Some("`nounconnected_drive") {
            self.unconnected_drive = None;
        } else if name.as_deref() == Some("`default_nettype") {
            if self.at_end() || self.current_span().start >= directive.end {
                return Err(self.error(ParseErrorKind::UnexpectedToken(
                    "missing default net type".into(),
                )));
            }
            let kind = implicit_nets::default_type(
                self.current().text.as_deref().unwrap_or(""),
                self.current_span(),
            )?;
            self.advance();
            if !self.at_end() && self.current_span().start < directive.end {
                return Err(self.error(ParseErrorKind::UnexpectedToken(
                    "extra default_nettype operand".into(),
                )));
            }
            self.net_defaults.push((directive.start, kind));
        } else if name.as_deref() == Some("`resetall") {
            self.net_defaults
                .push((directive.start, Some(DigitalNetKind::Wire)));
            self.unconnected_drive = None;
        } else if let Some(ignored) = name.as_deref().and_then(ignored_directive) {
            self.ignored_directives.push((ignored.into(), directive));
        }
        let mut operands = 0;
        while !self.at_end() && self.current_span().start < directive.end {
            self.advance();
            operands += 1;
        }
        // `` `begin_keywords `` always takes its version string (section
        // 19.11), which a comment may have pushed onto a later line.
        if operands == 0
            && name.as_deref() == Some("`begin_keywords")
            && self.check(TokenKind::StringLiteral)
        {
            self.advance();
        }
        Ok(())
    }

    /// Whether the current token closes a construct around a statement block
    /// (or ends the file), so it can only mean the block was left unclosed.
    fn at_block_closer(&self) -> bool {
        matches!(
            self.current().kind,
            TokenKind::Endmodule
                | TokenKind::Endfunction
                | TokenKind::Endgenerate
                | TokenKind::Endcase
                | TokenKind::Eof
        )
    }

    /// Whether the current token is a directive read past without effect.
    fn at_ignored_directive(&self) -> bool {
        self.check(TokenKind::Directive)
            && self
                .current()
                .text
                .as_deref()
                .and_then(ignored_directive)
                .is_some()
    }

    fn error(&self, kind: ParseErrorKind) -> ParseError {
        ParseError::new(kind, self.current_span())
    }
}

/// `directive` without its backtick, when it is one of
/// [`crate::preprocessor::IGNORED_DIRECTIVES`].
fn ignored_directive(directive: &str) -> Option<&str> {
    directive
        .strip_prefix('`')
        .filter(|name| crate::preprocessor::IGNORED_DIRECTIVES.contains(name))
}

/// Parse a number literal with scale factors
fn parse_number(s: &str) -> Result<f64, String> {
    parse_numeric_literal(s)?.as_exact_f64(s)
}

/// A word that opens a construct closed by a word of its own, which error
/// recovery reads to (see [`Parser::recover`]).
fn opens_construct(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Begin
            | TokenKind::Case
            | TokenKind::Casex
            | TokenKind::Casez
            | TokenKind::Fork
            | TokenKind::Task
            | TokenKind::Function
            | TokenKind::Generate
            | TokenKind::Specify
    )
}

/// A word that closes what [`opens_construct`] opens.
fn closes_construct(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::End
            | TokenKind::Endcase
            | TokenKind::Join
            | TokenKind::Endtask
            | TokenKind::Endfunction
            | TokenKind::Endgenerate
            | TokenKind::Endspecify
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;
    use crate::source::SourceId;

    fn parse(source: &str) -> SourceFile {
        let tokens = Lexer::new(source, SourceId::new(0))
            .collect_tokens()
            .expect("lex failed");
        Parser::new(&tokens).parse().expect("parse failed")
    }

    fn parse_module(source: &str) -> Module {
        let file = parse(source);
        for item in file.items {
            if let Item::Module(m) = item {
                return m;
            }
        }
        panic!("no module in source");
    }

    /// A source read as written runs no constant function: a generate loop
    /// bounded by one that never returns is the loop the author wrote. Read
    /// to elaborate, the same source runs the function, which the thread's
    /// abort hook ends.
    #[test]
    fn a_syntax_only_read_leaves_generates_as_written_and_runs_no_constant_function() {
        let source = "module m;\n\
                      \x20 function integer spin(input integer n);\n\
                      \x20   begin spin = n; while (spin > 0) spin = spin + 0; end\n\
                      \x20 endfunction\n\
                      \x20 localparam integer N = spin(1);\n\
                      \x20 genvar i;\n\
                      \x20 generate for (i = 0; i < N; i = i + 1) begin : g\n\
                      \x20   wire w;\n\
                      \x20 end endgenerate\n\
                      endmodule\n";
        let tokens = Lexer::new(source, SourceId::new(0))
            .collect_tokens()
            .expect("lex failed");
        let file = Parser::new(&tokens)
            .reading_syntax_only()
            .parse()
            .expect("the source reads as written");
        let Some(Item::Module(module)) = file.items.first() else {
            panic!("one module: {:?}", file.items);
        };
        assert_eq!(module.generates.len(), 1);
        assert!(module.generate_template.is_none());

        let elaborated = rspice_veriloga_runtime::loop_abort::with_hook(&|| true, || {
            Parser::new(&tokens).parse()
        });
        assert!(
            elaborated.is_err(),
            "the loop's bound is no constant once its function is stopped"
        );
    }

    fn parse_error(source: &str) -> ParseError {
        let tokens = Lexer::new(source, SourceId::new(0))
            .collect_tokens()
            .expect("lex failed");
        Parser::new(&tokens).parse().expect_err("parse succeeded")
    }

    #[test]
    fn default_nettypes_apply_at_each_implicit_declaration() {
        let source = "`default_nettype /* policy */\n// note\ntri0\n\
                      module m(input [1:0] a, input wire b);\n\
                      assign lo = 1'bz;\n\
                      `default_nettype tri1\nassign hi = 1'bz;\n\
                      `default_nettype triand\nassign both = 1'b0;\n\
                      `default_nettype wor\nassign either = 1'b1;\n\
                      `default_nettype wire\nassign plain = 1'b0;\nendmodule";
        let expanded = crate::preprocessor::Preprocessor::new()
            .preprocess_source(source)
            .unwrap();
        let module = parse_module(&expanded);
        let net = |name: &str| {
            module
                .digital_nets
                .iter()
                .find(|decl| decl.items.iter().any(|item| item.name == name))
                .unwrap_or_else(|| panic!("missing net {name}"))
        };
        assert!(net("a").range.is_some());
        for (name, kind) in [
            ("a", DigitalNetKind::Tri0),
            ("b", DigitalNetKind::Wire),
            ("lo", DigitalNetKind::Tri0),
            ("hi", DigitalNetKind::Tri1),
            ("both", DigitalNetKind::Wand),
            ("either", DigitalNetKind::Wor),
            ("plain", DigitalNetKind::Wire),
        ] {
            assert_eq!(net(name).kind.resolved_kind(), kind, "{name}");
        }
        assert_eq!(net("both").kind.keyword(), "triand");
    }

    #[test]
    fn attributes_accept_expressions_and_operator_or_connection_sites() {
        let module = parse_module(
            r#"module annotated(input wire [3:0] a, b, output wire y);
            localparam integer n = 2;
            (* cost = n * 3 + 1, mask = {n{2'b01}}, enabled = !n ? 0 : n[0] *) wire [3:0] tmp;
            assign tmp = - (* name = "neg" *) a + (* adder *) b;
            assign y = tmp[0] ? (* mux *) &tmp : 0;
            cell_a one((* input_pin *) .p(a), (* data *) .q(b));
            cell_a two((* input_pin *) a, (* data *) b);
            endmodule"#,
        );
        assert_eq!(module.continuous_assigns.len(), 2);
        assert!(matches!(
            module.instances[0].connections[0],
            Connection::Named { .. }
        ));
        assert!(matches!(
            module.instances[1].connections[1],
            Connection::Ordered { .. }
        ));
        parse_error("module bad; (* cost = 2 + *) wire a; endmodule");
        parse_error("module bad; wire a; assign a = 2 *); endmodule");
    }

    /// An unknown directive's operand must leave with the directive. Before
    /// the span-widening rule the `wire` of `` `default_nettype wire `` reached
    /// the top-level item loop on its own and failed there.
    #[test]
    fn an_unknown_directive_takes_its_operand_with_it() {
        let file = parse(
            "`default_nettype wire\n\
             module a(p);\n\
             inout p;\n\
             electrical p;\n\
             endmodule\n",
        );
        assert_eq!(file.items.len(), 1);
        assert!(matches!(file.items.first(), Some(Item::Module(_))));
    }

    /// The operand belongs to the directive only when the directive opens the
    /// line. A backtick inside a line is a macro invocation the preprocessor
    /// could not expand, and what follows it on that line is code — dropping it
    /// would delete the author's source rather than a directive's argument.
    #[test]
    fn a_directive_inside_a_line_keeps_the_rest_of_the_line() {
        let tokens = Lexer::new("x = `UNDEFINED + 1;", SourceId::new(0))
            .collect_tokens()
            .expect("lex failed");
        let directive = tokens
            .iter()
            .find(|token| token.kind == TokenKind::Directive)
            .expect("a directive token");
        assert_eq!(directive.text.as_deref(), Some("`UNDEFINED"));
        assert!(
            tokens.iter().any(|token| token.kind == TokenKind::Plus),
            "the code after a mid-line directive stays in the stream"
        );
    }

    #[test]
    fn attributes_do_not_swallow_declarations() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                (* desc="Resistance", units="Ohm" *) parameter real r = 1.0;
            endmodule"#,
        );
        assert_eq!(m.parameters.len(), 1);
        assert_eq!(m.parameters[0].name.as_str(), "r");
        assert_eq!(m.parameters[0].description.as_deref(), Some("Resistance"));
        assert_eq!(m.parameters[0].units.as_deref(), Some("Ohm"));
    }

    #[test]
    fn module_attributes_are_accepted_before_and_after_the_port_list() {
        let m = parse_module(
            r#"(* source="canonical" *)
            module a(p, n) (* model_group="BJT" level=504 *);
                inout p, n;
                electrical p, n;
            endmodule"#,
        );

        assert_eq!(m.attributes.len(), 3);
        assert_eq!(m.attributes[0].name.as_str(), "source");
        assert_eq!(m.attributes[1].name.as_str(), "model_group");
        assert_eq!(m.attributes[2].name.as_str(), "level");
    }

    #[test]
    fn multi_name_parameter_declarations() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                parameter real a = 1.0, b = 2.0 from (0:inf);
            endmodule"#,
        );
        assert_eq!(m.parameters.len(), 2);
        assert_eq!(m.parameters[0].name.as_str(), "a");
        assert!(m.parameters[0].range.is_none());
        assert_eq!(m.parameters[1].name.as_str(), "b");
        assert!(m.parameters[1].range.is_some());
    }

    #[test]
    fn parameter_array_declarations_preserve_explicit_type_and_ordered_dimensions() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                parameter count = 2;
                parameter real taps[count:0][1:count] = '{'{1.0, 2.0}, '{3.0, 4.0}};
            endmodule"#,
        );

        assert!(!m.parameters[0].type_is_explicit);
        assert!(m.parameters[1].type_is_explicit);
        assert_eq!(m.parameters[1].param_type, ParamType::Real);
        assert_eq!(m.parameters[1].dimensions.len(), 2);
        assert!(matches!(
            m.parameters[1].dimensions[0].start,
            Expression::Identifier(ref identifier) if identifier.name == "count"
        ));
        assert!(matches!(
            m.parameters[1].dimensions[0].end,
            Expression::Number(ref number) if number.value == 0.0
        ));
        assert!(matches!(
            m.parameters[1].dimensions[1].start,
            Expression::Number(ref number) if number.value == 1.0
        ));
        assert!(matches!(
            m.parameters[1].dimensions[1].end,
            Expression::Identifier(ref identifier) if identifier.name == "count"
        ));
        assert!(matches!(
            m.parameters[1].default,
            Some(Expression::ArrayLiteral(ref literal)) if literal.assignment_pattern
        ));
    }

    /// A brace list given to an unpacked array is the array's value, as the
    /// assignment pattern is; given to a scalar it stays a concatenation.
    #[test]
    fn a_brace_list_reads_as_an_array_value_only_where_an_array_takes_it() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                parameter real pattern[0:0] = '{1.0};
                parameter real braces[0:0] = {1.0};
                parameter integer packed = {1'b1, 1'b0};
            endmodule"#,
        );

        for parameter in &m.parameters[..2] {
            assert!(matches!(
                parameter.default,
                Some(Expression::ArrayLiteral(ref literal)) if literal.assignment_pattern
            ));
        }
        assert!(matches!(
            m.parameters[2].default,
            Some(Expression::ArrayLiteral(ref literal)) if !literal.assignment_pattern
        ));
    }

    #[test]
    fn brace_replication_is_retained_without_expansion() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                parameter real w = 1.0;
                parameter real repeated[0:3] = {4{w}};
            endmodule"#,
        );

        let Some(Expression::ArrayLiteral(literal)) = &m.parameters[1].default else {
            panic!("expected an array value");
        };
        assert!(literal.assignment_pattern);
        assert_eq!(literal.elements.len(), 1);
        let ArrayLiteralElement::Replication(replication) = &literal.elements[0] else {
            panic!("expected replication item");
        };
        assert!(matches!(
            replication.count.as_ref(),
            Expression::Number(number) if number.raw == "4"
        ));
        assert_eq!(replication.elements.len(), 1);
        assert!(matches!(
            &replication.elements[0],
            ArrayLiteralElement::Value(Expression::Identifier(identifier))
                if identifier.name == "w"
        ));
    }

    #[test]
    fn nested_replication_is_retained_recursively() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                parameter real w = 1.0;
                parameter real repeated[0:5] = {2{3{w}}};
            endmodule"#,
        );

        let Some(Expression::ArrayLiteral(literal)) = &m.parameters[1].default else {
            panic!("expected concatenation");
        };
        let ArrayLiteralElement::Replication(outer) = &literal.elements[0] else {
            panic!("expected outer replication");
        };
        assert!(matches!(
            outer.count.as_ref(),
            Expression::Number(number) if number.raw == "2"
        ));
        let ArrayLiteralElement::Replication(inner) = &outer.elements[0] else {
            panic!("expected nested replication");
        };
        assert!(matches!(
            inner.count.as_ref(),
            Expression::Number(number) if number.raw == "3"
        ));
        assert!(matches!(
            &inner.elements[0],
            ArrayLiteralElement::Value(Expression::Identifier(identifier))
                if identifier.name == "w"
        ));
    }

    #[test]
    fn assignment_pattern_replication_preserves_pattern_identity() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                parameter real repeated[0:4] = '{5{0.0}};
            endmodule"#,
        );

        let Some(Expression::ArrayLiteral(literal)) = &m.parameters[0].default else {
            panic!("expected assignment pattern");
        };
        assert!(literal.assignment_pattern);
        let ArrayLiteralElement::Replication(replication) = &literal.elements[0] else {
            panic!("expected replication item");
        };
        assert!(matches!(
            replication.count.as_ref(),
            Expression::Number(number) if number.raw == "5"
        ));
        assert!(matches!(
            &replication.elements[0],
            ArrayLiteralElement::Value(Expression::Number(number))
                if number.raw == "0.0"
        ));
    }

    #[test]
    fn empty_brace_forms_are_rejected() {
        for initializer in ["{}", "'{}", "{4{}}", "'{4{}}"] {
            let source = format!(
                "module a(p); inout p; electrical p; parameter real x[0:0] = {initializer}; endmodule"
            );
            let error = parse_error(&source);
            assert!(
                matches!(
                    error.kind,
                    ParseErrorKind::Expected { ref expected, .. }
                        if expected == "one or more brace elements"
                ),
                "unexpected error for {initializer}: {error}"
            );
        }
    }

    #[test]
    fn trailing_brace_commas_are_rejected() {
        for initializer in ["{1,}", "'{1,}", "{2{1,}}", "'{2{1,}}"] {
            let source = format!(
                "module a(p); inout p; electrical p; parameter real x[0:0] = {initializer}; endmodule"
            );
            let error = parse_error(&source);
            assert!(
                matches!(
                    error.kind,
                    ParseErrorKind::Expected { ref expected, .. }
                        if expected == "brace element after comma"
                ),
                "unexpected error for {initializer}: {error}"
            );
        }
    }

    #[test]
    fn parameter_exclude_and_multiple_ranges() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                parameter real c = 1.0 from [0:1) from (2:3] exclude 0.5;
            endmodule"#,
        );
        let range = m.parameters[0].range.as_ref().expect("range");
        assert_eq!(range.bounds.len(), 2);
        assert!(range.bounds[0].lower_inclusive);
        assert!(!range.bounds[0].upper_inclusive);
        assert!(!range.bounds[1].lower_inclusive);
        assert!(range.bounds[1].upper_inclusive);
        assert_eq!(range.exclude.len(), 1);
    }

    #[test]
    fn variable_initializers_and_arrays() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                real x = 1.0, y;
                real z[0:4];
                integer i = 3;
            endmodule"#,
        );
        assert_eq!(m.variables.len(), 3);
        let items: Vec<_> = m.variables.iter().flat_map(|d| &d.items).collect();
        assert_eq!(items.len(), 4);
        assert!(items[0].init.is_some());
        assert!(items[1].init.is_none());
        assert_eq!(items[2].dimensions.len(), 1);
        assert!(items[3].init.is_some());
    }

    #[test]
    fn analog_initial_block_parses() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                real x;
                analog initial begin
                    x = 1.0;
                end
                analog I(p, n) <+ x * V(p, n);
            endmodule"#,
        );
        assert!(m.analog_initial.is_some());
        assert_eq!(m.analog_initial.as_ref().unwrap().statements.len(), 1);
        assert!(m.analog_block.is_some());
    }

    #[test]
    fn multiple_analog_blocks_merge() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                analog I(p, n) <+ V(p, n);
                analog I(p, n) <+ 2.0 * V(p, n);
            endmodule"#,
        );
        assert_eq!(m.analog_block.as_ref().unwrap().statements.len(), 2);
    }

    #[test]
    fn escaped_instance_name_requires_no_parameter_list() {
        let m = parse_module(r#"module parent(p); inout p; leaf \odd-name (p); endmodule"#);
        assert_eq!(m.instances[0].name.as_str(), "odd-name");
    }

    #[test]
    fn module_instances_retain_named_bindings_and_unconnected_ports() {
        let m = parse_module(
            r#"module parent(p, n);
                inout p, n;
                electrical p, n;
                child #(.gain(2.0)) first (.p(p), .n(n)), second (.p(p), .n());
            endmodule"#,
        );

        assert_eq!(m.instances.len(), 2);
        assert_eq!(m.instances[0].module.as_str(), "child");
        assert_eq!(m.instances[0].name.as_str(), "first");
        assert_eq!(m.instances[0].parameters.len(), 1);
        assert_eq!(m.instances[0].parameters[0].name.as_deref(), Some("gain"));
        assert!(matches!(
            m.instances[1].connections[1],
            Connection::Named {
                ref port,
                signal: None,
                ..
            } if port.as_str() == "n"
        ));
    }

    #[test]
    fn module_instances_retain_ordered_parameters_connections_and_holes() {
        let m = parse_module(
            r#"module parent(p, n);
                inout p, n;
                electrical p, n;
                child #(2.0, 3.0) device (p, , n);
            endmodule"#,
        );

        let instance = &m.instances[0];
        assert!(
            instance
                .parameters
                .iter()
                .all(|parameter| parameter.name.is_none())
        );
        assert_eq!(instance.connections.len(), 3);
        assert!(matches!(
            instance.connections[1],
            Connection::Ordered { signal: None, .. }
        ));
    }

    #[test]
    fn named_branch_declarations() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                branch (p, n) res, cap;
                analog I(res) <+ V(res);
            endmodule"#,
        );
        assert_eq!(m.branches.len(), 2);
        assert_eq!(m.branches[0].name.as_str(), "res");
        assert_eq!(m.branches[0].pos.as_str(), "p");
        assert_eq!(m.branches[0].neg.as_str(), "n");
        assert_eq!(m.branches[1].name.as_str(), "cap");
    }

    #[test]
    fn angle_bracket_named_branch_access_parses() {
        let m = parse_module(
            r#"module a(c, e);
                inout c, e;
                electrical c, e;
                branch (c, e) coll;
                real ic;
                analog begin
                    ic = I(<coll>);
                    I(<coll>) <+ ic;
                end
            endmodule"#,
        );
        let stmts = &m.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::Assignment(assign) = &stmts[0] else {
            panic!("expected branch-current assignment");
        };
        assert!(matches!(
            assign.value,
            Expression::BranchAccess(BranchAccess::Branch { .. })
        ));
        let AnalogStatement::Contribution(contrib) = &stmts[1] else {
            panic!("expected named branch contribution");
        };
        assert!(matches!(
            contrib.target,
            BranchAccess::Branch { ref name, .. } if name.as_str() == "coll"
        ));
    }

    #[test]
    fn numeric_zero_branch_endpoint_parses_as_ground() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                real sensed;
                analog begin
                    sensed = I(p, 0);
                    I(p, 0) <+ sensed;
                end
            endmodule"#,
        );

        let stmts = &m.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::Assignment(assign) = &stmts[0] else {
            panic!("expected branch-current assignment");
        };
        assert!(matches!(
            assign.value,
            Expression::BranchAccess(BranchAccess::Nodes {
                ref pos,
                neg: Some(ref neg),
                ..
            }) if pos.as_str() == "p" && neg.as_str() == "0"
        ));

        let AnalogStatement::Contribution(contrib) = &stmts[1] else {
            panic!("expected branch-current contribution");
        };
        assert!(matches!(
            contrib.target,
            BranchAccess::Nodes {
                ref pos,
                neg: Some(ref neg),
                ..
            } if pos.as_str() == "p" && neg.as_str() == "0"
        ));
    }

    #[test]
    fn user_discipline_net_declaration() {
        let m = parse_module(
            r#"module a(p, n, t);
                inout p, n, t;
                electrical p, n;
                thermal t;
                electrical mid;
            endmodule"#,
        );
        assert_eq!(m.nets.len(), 3);
        assert_eq!(m.nets[1].discipline.as_deref(), Some("thermal"));
        assert_eq!(m.nets[1].names, vec![SmolStr::from("t")]);
    }

    #[test]
    fn ansi_port_list() {
        let m = parse_module(
            r#"module a(inout electrical p, n, input electrical g);
            endmodule"#,
        );
        assert_eq!(m.ports.len(), 3);
        assert_eq!(m.port_declarations.len(), 3);
        assert_eq!(m.port_declarations[0].direction, PortDirection::Inout);
        assert_eq!(m.port_declarations[1].direction, PortDirection::Inout);
        assert_eq!(
            m.port_declarations[1].discipline.as_deref(),
            Some("electrical")
        );
        assert_eq!(m.port_declarations[2].direction, PortDirection::Input);
    }

    #[test]
    fn repeat_statement_parses() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                real x;
                analog begin
                    repeat (3) x = x + 1.0;
                end
            endmodule"#,
        );
        let stmts = &m.analog_block.as_ref().unwrap().statements;
        assert!(matches!(stmts[0], AnalogStatement::Repeat(_)));
    }

    #[test]
    fn block_local_variable_declarations() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                analog begin : calc
                    real tmp;
                    tmp = V(p, n);
                    I(p, n) <+ tmp;
                end
            endmodule"#,
        );
        let stmts = &m.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::Block(block) = &stmts[0] else {
            panic!("expected block");
        };
        assert_eq!(block.variables.len(), 1);
        assert_eq!(block.statements.len(), 2);
    }

    #[test]
    fn attributes_may_decorate_block_local_variable_declarations() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                analog begin : calc
                    (* desc="Effective width", units="m" *) real width;
                    width = V(p, n);
                    I(p, n) <+ width;
                end
            endmodule"#,
        );
        let stmts = &m.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::Block(block) = &stmts[0] else {
            panic!("expected block");
        };
        assert_eq!(block.variables.len(), 1);
        assert_eq!(block.variables[0].items[0].name.as_str(), "width");
        assert_eq!(block.statements.len(), 2);
    }

    #[test]
    fn event_expressions() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                real x;
                analog begin
                    @(initial_step) x = 1.0;
                    @(cross(V(p, n), 1)) x = 2.0;
                    @(initial_step or final_step) x = 3.0;
                end
            endmodule"#,
        );
        let stmts = &m.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::EventControl(e1) = &stmts[0] else {
            panic!("expected event control");
        };
        assert!(matches!(e1.event, EventExpr::InitialStep { .. }));
        let AnalogStatement::EventControl(e2) = &stmts[1] else {
            panic!("expected event control");
        };
        let EventExpr::Cross {
            direction: Some(direction),
            ..
        } = &e2.event
        else {
            panic!("expected directed cross event");
        };
        assert!(matches!(
            direction.as_ref(),
            Expression::Number(number) if number.value == 1.0
        ));
        let AnalogStatement::EventControl(e3) = &stmts[2] else {
            panic!("expected event control");
        };
        assert!(matches!(e3.event, EventExpr::Or { .. }));
    }

    #[test]
    fn cross_event_direction_accepts_an_analog_expression() {
        let module = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                real direction, x;
                analog begin
                    direction = V(p, n) >= 0.0 ? 1.0 : -1.0;
                    @(cross(V(p, n), direction)) x = x + 1.0;
                end
            endmodule"#,
        );
        let statements = &module.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::EventControl(event) = &statements[1] else {
            panic!("expected event control");
        };
        let EventExpr::Cross {
            direction: Some(direction),
            ..
        } = &event.event
        else {
            panic!("expected directed cross event");
        };
        assert!(matches!(
            direction.as_ref(),
            Expression::Identifier(identifier) if identifier.name == "direction"
        ));
    }

    #[test]
    fn event_controls_reject_invalid_null_argument_dependencies() {
        for (event, expected) in [
            ("cross(V(p, n), , 1.0e-9)", "tolerances require"),
            ("cross(V(p, n), 1, , 1.0e-3)", "expr_tol requires"),
            ("above(V(p, n), , 1.0e-3)", "expr_tol requires"),
            ("cross(, 1)", "expression may not be null"),
            ("timer(,1)", "start_time may not be null"),
            ("timer(1,,,)", "enable may not be null"),
            ("cross(V(p),1,,,)", "enable may not be null"),
            ("above(V(p),,,)", "enable may not be null"),
        ] {
            let source = format!(
                "module a(p, n); inout p, n; electrical p, n; real x; analog @({event}) x = 1.0; endmodule"
            );
            let diagnostic = parse_error(&source).to_string();
            assert!(
                diagnostic.contains(expected),
                "{event} produced the wrong diagnostic: {diagnostic}"
            );
        }
    }

    #[test]
    fn step_events_preserve_analysis_filters() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                real x;
                analog begin
                    @(initial_step("dc", "tran")) x = 1.0;
                    @(final_step("ac")) x = 2.0;
                end
            endmodule"#,
        );
        let stmts = &m.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::EventControl(initial) = &stmts[0] else {
            panic!("expected initial-step event control");
        };
        let EventExpr::InitialStep { analyses, .. } = &initial.event else {
            panic!("expected initial-step event");
        };
        assert_eq!(
            analyses
                .iter()
                .map(|analysis| analysis.value.as_str())
                .collect::<Vec<_>>(),
            ["dc", "tran"]
        );

        let AnalogStatement::EventControl(final_step) = &stmts[1] else {
            panic!("expected final-step event control");
        };
        let EventExpr::FinalStep { analyses, .. } = &final_step.event else {
            panic!("expected final-step event");
        };
        assert_eq!(analyses[0].value.as_str(), "ac");
    }

    #[test]
    fn array_literal_expression() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                analog V(p, n) <+ laplace_nd(I(p, n), '{1.0, 2.0}, '{0.5});
            endmodule"#,
        );
        let stmts = &m.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::Contribution(c) = &stmts[0] else {
            panic!("expected contribution");
        };
        let Expression::Call(call) = &c.value else {
            panic!("expected call, got {:?}", c.value);
        };
        assert_eq!(call.name.as_str(), "laplace_nd");
        assert!(matches!(
            call.args[1],
            Expression::ArrayLiteral(ref array) if array.assignment_pattern
        ));
    }

    #[test]
    fn binary_tiers_preserve_grouping_and_operand_spans() {
        let tiers = ["||", "&&", "|", "^", "&", "==", "<", "<<", "+", "*", "**"];
        for (i, first) in tiers.iter().enumerate() {
            for (j, second) in tiers.iter().enumerate() {
                let source = format!("a {first} b {second} c");
                let tokens = Lexer::new(&source, SourceId::new(0))
                    .collect_tokens()
                    .unwrap();
                let mut parser = Parser::new(&tokens);
                let Expression::Binary(root) = parser.parse_expression().unwrap() else {
                    panic!("expected binary expression for {source}");
                };
                assert!(parser.at_end(), "{source}");
                let text = |expr: &Expression| {
                    let span = expr.span();
                    &source[span.start as usize..span.end as usize]
                };
                if i >= j {
                    assert_eq!(text(&root.left), format!("a {first} b"), "{source}");
                    assert_eq!(text(&root.right), "c", "{source}");
                } else {
                    assert_eq!(text(&root.left), "a", "{source}");
                    assert_eq!(text(&root.right), format!("b {second} c"), "{source}");
                }
            }
        }
    }

    #[test]
    fn bitwise_and_shift_expressions_parse_with_precedence() {
        let m = parse_module(
            r#"module a(p, n);
                inout p, n;
                electrical p, n;
                real a, b, c, d;
                real y1, y2, y3, y4, y5, y6;
                analog begin
                    y1 = a << b + c;
                    y2 = a + b << c;
                    y3 = a & b ^ c | d;
                    y4 = a == b & c != d;
                    y5 = a == b < c;
                    y6 = a < b == c < d;
                end
            endmodule"#,
        );
        let statements = &m.analog_block.as_ref().unwrap().statements;

        let assignment_value = |index: usize| {
            let AnalogStatement::Assignment(assign) = &statements[index] else {
                panic!("expected assignment {index}");
            };
            &assign.value
        };

        let Expression::Binary(y1) = assignment_value(0) else {
            panic!("expected y1 binary expression");
        };
        assert_eq!(y1.op, BinaryOp::Shl);
        assert!(matches!(*y1.right, Expression::Binary(ref b) if b.op == BinaryOp::Add));

        let Expression::Binary(y2) = assignment_value(1) else {
            panic!("expected y2 binary expression");
        };
        assert_eq!(y2.op, BinaryOp::Shl);
        assert!(matches!(*y2.left, Expression::Binary(ref b) if b.op == BinaryOp::Add));

        let Expression::Binary(y3) = assignment_value(2) else {
            panic!("expected y3 binary expression");
        };
        assert_eq!(y3.op, BinaryOp::BitOr);
        assert!(matches!(*y3.left, Expression::Binary(ref b) if b.op == BinaryOp::BitXor));

        let Expression::Binary(y4) = assignment_value(3) else {
            panic!("expected y4 binary expression");
        };
        assert_eq!(y4.op, BinaryOp::BitAnd);
        assert!(matches!(*y4.left, Expression::Binary(ref b) if b.op == BinaryOp::Eq));
        assert!(matches!(*y4.right, Expression::Binary(ref b) if b.op == BinaryOp::Ne));

        let Expression::Binary(y5) = assignment_value(4) else {
            panic!("expected y5 binary expression");
        };
        assert_eq!(y5.op, BinaryOp::Eq);
        assert!(matches!(*y5.right, Expression::Binary(ref b) if b.op == BinaryOp::Lt));

        let Expression::Binary(y6) = assignment_value(5) else {
            panic!("expected y6 binary expression");
        };
        assert_eq!(y6.op, BinaryOp::Eq);
        assert!(matches!(*y6.left, Expression::Binary(ref b) if b.op == BinaryOp::Lt));
        assert!(matches!(*y6.right, Expression::Binary(ref b) if b.op == BinaryOp::Lt));
    }

    #[test]
    fn case_default_without_colon() {
        let m = parse_module(
            r#"module a(p);
                inout p;
                electrical p;
                integer s;
                real x;
                analog case (s)
                    0: x = 1.0;
                    1, 2: x = 2.0;
                    default x = 3.0;
                endcase
            endmodule"#,
        );
        let stmts = &m.analog_block.as_ref().unwrap().statements;
        let AnalogStatement::Case(case) = &stmts[0] else {
            panic!("expected case");
        };
        assert_eq!(case.items.len(), 2);
        assert!(case.default.is_some());
    }

    #[test]
    fn scale_factor_values() {
        assert_eq!(parse_number("1k").unwrap(), 1e3);
        assert_eq!(parse_number("1K").unwrap(), 1e3);
        assert_eq!(parse_number("2.5M").unwrap(), 2.5e6);
        assert_eq!(parse_number("1meg").unwrap(), 1e6);
        assert_eq!(parse_number("1Meg").unwrap(), 1e6);
        assert_eq!(parse_number("1MEG").unwrap(), 1e6);
        assert_eq!(parse_number("3m").unwrap(), 3e-3);
        assert_eq!(parse_number("4u").unwrap(), 4e-6);
        assert_eq!(parse_number("5n").unwrap(), 5e-9);
        assert_eq!(parse_number("6p").unwrap(), 6e-12);
        assert_eq!(parse_number("7f").unwrap(), 7e-15);
        assert_eq!(parse_number("8a").unwrap(), 8e-18);
        assert_eq!(parse_number("9T").unwrap(), 9e12);
        assert_eq!(parse_number("10G").unwrap(), 10e9);
    }

    #[test]
    fn based_literals_preserve_raw_spelling_and_apply_width_and_signedness() {
        let module = parse_module(
            r#"module based;
                parameter integer neg_one = 8'shFF;
                parameter integer truncated = 4 'h 1F;
                parameter integer exact_large = 54'h20_0000_0000_0000;
            endmodule"#,
        );
        for (index, raw, expected) in [
            (0, "8'shFF", -1.0),
            (1, "4 'h 1F", 15.0),
            (2, "54'h20_0000_0000_0000", 9_007_199_254_740_992.0),
        ] {
            let Some(Expression::Number(number)) = &module.parameters[index].default else {
                panic!("expected numeric default");
            };
            assert_eq!(number.raw.as_str(), raw);
            assert_eq!(number.value, expected);
        }
    }

    #[test]
    fn numeric_underscores_do_not_change_values() {
        assert_eq!(parse_number("1_000_000").unwrap(), 1_000_000.0);
        assert_eq!(parse_number("1_2.3_4").unwrap(), 12.34);
        assert_eq!(parse_number("1.0e1_2").unwrap(), 1.0e12);
        assert_eq!(parse_number("2_5k").unwrap(), 25_000.0);
        assert_eq!(parse_number("1__000__").unwrap(), 1_000.0);
        assert_eq!(parse_number("1__2.3__4__").unwrap(), 12.34);
        assert_eq!(parse_number("1e__3__").unwrap(), 1_000.0);
        assert_eq!(parse_number("1.0__").unwrap(), 1.0);
        assert_eq!(parse_number("8'h1234_5678_9ABC_DEFF").unwrap(), 255.0);
        assert_eq!(
            parse_number("9_007_199_254_740_992").unwrap(),
            9_007_199_254_740_992.0
        );
        assert!(parse_number("9_007_199_254_740_993").is_err());
    }

    #[test]
    fn based_integer_beyond_scalar_precision_retains_its_exact_bits() {
        let module = parse_module(
            r#"module exact;
            parameter integer value = 54'h20_0000_0000_0001;
        endmodule"#,
        );
        let Some(Expression::Digital(DigitalExpr::FourState(literal))) =
            &module.parameters[0].default
        else {
            panic!("expected an exact bit literal")
        };
        assert_eq!(literal.value.raw, "54'h20_0000_0000_0001");
        assert_eq!(literal.value.width(), 54);
        assert_eq!(literal.value.bits[0], crate::four_state::FourStateBit::One);
        assert_eq!(literal.value.bits[53], crate::four_state::FourStateBit::One);
        assert!(
            literal.value.bits[1..53]
                .iter()
                .all(|bit| *bit == crate::four_state::FourStateBit::Zero)
        );
    }
}

/// Fold every comparison of two strings, given each string parameter's value.
pub(crate) fn substitute_string_parameters(
    module: &mut Module,
    values: std::collections::HashMap<SmolStr, SmolStr>,
) {
    generate::substitute_string_parameters(module, values);
}

/// These constructs disappear on successful expansion, so the binding
/// pass can recognize a deferred default even after types were substituted.
pub(crate) fn pending_expansion(module: &Module) -> bool {
    !module.generates.is_empty() || generate::declares_instance_arrays(module)
}

/// A package declaration has no parsing module to record a
/// parameter's deferred packed axes. Register them on import, before
/// generating a branch or querying a dimension, just like a localparam.
pub(crate) fn mark_imported_parameters(module: &mut Module, added: usize) {
    for p in module.localparams.iter().take(added) {
        if generate::packed::vector_pattern_default(p) {
            module.packed_rows.entry(p.name.clone()).or_default();
        }
    }
}

fn defer_named_types(module: &Module, external: bool) -> bool {
    if module.language != SourceLanguage::SystemVerilog || !pending_expansion(module) {
        return false;
    }
    // Even an executed constant call can be truncated by an unbound
    // result or formal. Ordinary built-in queries can still expand here.
    module.digital_routines.iter().any(|routine| {
        matches!(&routine.kind, DigitalRoutineKind::Function(result) if result.named.is_some())
            || routine.arguments.iter().any(|arg| arg.ty.named.is_some())
    }) || module.queries_bits
        && (external
            || !module.typedefs.is_empty()
            || !module.nettypes.is_empty()
            || !module.imports.is_empty()
            || module
                .identifier_uses
                .iter()
                .any(|(name, _)| name.contains("::")))
}

/// The initial expansion of a generic module runs after binding its types.
pub(crate) fn expand_generic_declaration(module: &mut Module) -> Result<(), ParseError> {
    if let Some(template) = &module.generate_template {
        let mut next = template.next_process_id;
        generate::expand(module, &mut next)?;
    }
    Ok(())
}

/// Rebuild generated items from authored structure after parameter specialization.
pub(crate) fn expand_specialized_generates(module: &mut Module) -> crate::error::CompileResult<()> {
    let Some(template) = &module.generate_template else {
        return Ok(());
    };
    let mut expanded = template.module.clone();
    if generate::packed::has_parameters(&expanded) {
        // Only explicit overrides survive a new specialization. Reuse the
        // authored dimensions and defaults, never the previous flat width.
        for (decl, actual) in expanded.parameters.iter_mut().zip(&module.parameters) {
            if actual.is_given {
                decl.default = actual.default.clone();
                decl.is_given = true;
            }
        }
    } else {
        expanded.parameters = module.parameters.clone();
    }
    expanded.type_template = module.type_template.clone();
    expanded.reference_sources = module.reference_sources.clone();
    expanded.reference_context = module.reference_context.clone();
    expanded.unspecialized_parameters = module.unspecialized_parameters.clone();
    let mut next_process_id = template.next_process_id;
    generate::expand(&mut expanded, &mut next_process_id)?;
    if expanded.sv_types.is_some() || expanded.language == SourceLanguage::SystemVerilog {
        crate::semantic::packages::type_parameters::generated_objects(&mut expanded)?;
    }
    crate::semantic::defparam::apply_generated(&mut expanded, &template.defparams)?;
    expanded.generate_template = Some(template.clone());
    crate::semantic::packages::aggregates::specialize(&mut expanded)?;
    *module = expanded;
    crate::semantic::source_references::bind(module)?;
    Ok(())
}
