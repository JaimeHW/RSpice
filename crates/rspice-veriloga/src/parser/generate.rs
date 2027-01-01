//! Generate regions: the grammar of IEEE 1364-2005 section 12.4, and the
//! elaboration-time unrolling that removes it again.
//!
//! # Why the unrolling is here
//!
//! Section 12.4 makes a generate region an *elaboration-time* construct. It
//! contributes no run-time behaviour of its own: what it contributes is module
//! items, decided once, from constants. So the honest place for it is a pass
//! that turns a module with generate regions into the module the author would
//! have had to write by hand, and everything after that pass — semantic
//! analysis, digital elaboration, lowering, the event kernel — sees only the
//! flat result and needs no arm for a generate anything.
//!
//! The parser retains the authored template. The same expansion runs again after
//! instance parameter specialization, before either domain allocates state.
//!
//! # What identity the unrolled items get
//!
//! Section 12.4.2 gives a generate block a hierarchical name, and a loop's
//! iterations are distinguished by the genvar's value: the instance `stage`
//! inside `begin : bit_slice` at `i == 3` is `bit_slice[3].stage`. That is the
//! name this pass writes onto the instance, so the digital elaborator's own
//! path qualification produces `bit_slice[3].stage.a` for its ports, and two
//! iterations are two instances a scheduler and a resolver can tell apart —
//! the same identity discipline the hierarchy flattening already keeps.
//!
//! A process gets a fresh [`DigitalProcessId`](crate::ast::DigitalProcessId)
//! per iteration, for the same reason: two copies of one `always` block are two
//! things to resume, not one resumed twice.
//!
//! A continuous assignment gets no name at all, because it never had one. It
//! is a driver on whatever net its target names, and that net is outside the
//! block or a net in its concrete generated scope.
//!
//! Generated declarations have concrete scoped names shared by analog and digital
//! lowering. Local constants are available to nested generate schemes; local
//! storage, branches and analog functions remain independent per occurrence.

mod calls;
pub(crate) use calls::bind_routine_calls;
pub(super) use calls::{bind_before_generate, default_read};
mod hierarchy;
pub(super) mod packed;
mod scope;

use super::Parser;
use crate::ast::*;
use crate::error::{ParseError, ParseErrorKind};
use crate::lexer::TokenKind;
use crate::semantic::packages::aggregates::Access;
use crate::semantic::packages::records::RecordAccess;
use crate::source::Span;
use smol_str::SmolStr;
use std::collections::HashMap;

impl Parser<'_> {
    // ------------------------------------------------------------------
    // Grammar
    // ------------------------------------------------------------------

    /// `genvar name [, name]* ;`
    pub(super) fn parse_genvar_decl(&mut self) -> Result<GenvarDecl, ParseError> {
        let start = self.current_span();
        self.expect(TokenKind::Genvar)?;
        let mut names = Vec::new();
        loop {
            names.push(SmolStr::from(self.expect_identifier("genvar name")?));
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(GenvarDecl {
            names,
            span: start.extend(self.previous_span()),
        })
    }

    /// `generate <generate item>* endgenerate`
    pub(super) fn parse_generate_region(&mut self, module: &mut Module) -> Result<(), ParseError> {
        self.expect(TokenKind::Generate)?;
        while !self.check(TokenKind::Endgenerate) && !self.at_end() {
            match self.current().kind {
                TokenKind::For | TokenKind::If | TokenKind::Case | TokenKind::Begin => {
                    module.generates.push(self.parse_generate_construct()?);
                }
                TokenKind::Generate => {
                    return Err(ParseError::expected(
                        "a generate item without reopening a region (IEEE 1364-2005 section 12.4)",
                        "a nested generate region",
                        self.current_span(),
                    ));
                }
                // A region is not a lexical scope. Only its generated blocks
                // introduce scopes; direct module items retain the owner scope.
                _ => self.parse_module_item(module)?,
            }
        }
        self.expect(TokenKind::Endgenerate)?;
        Ok(())
    }

    /// One generate item.
    ///
    /// `for`, `if`, and `case` open the three conditional-generate forms of
    /// sections 12.4.1 and 12.4.2. Nothing else can: no module item begins with
    /// one of those keywords, so the dispatch needs no lookahead.
    pub(super) fn parse_generate_construct(&mut self) -> Result<GenerateConstruct, ParseError> {
        self.parse_generate_construct_level()
    }

    fn parse_generate_construct_level(&mut self) -> Result<GenerateConstruct, ParseError> {
        match self.current().kind {
            TokenKind::For => self.parse_generate_loop(),
            TokenKind::If => self.parse_generate_conditional(),
            TokenKind::Case => self.parse_generate_case(),
            _ => Ok(GenerateConstruct::Block(self.parse_generate_block()?)),
        }
    }

    fn parse_generate_loop(&mut self) -> Result<GenerateConstruct, ParseError> {
        let start = self.current_span();
        self.advance(); // `for`
        self.expect(TokenKind::LParen)?;
        let declares_genvar = (self.language == SourceLanguage::SystemVerilog
            || self.icarus_extensions && self.language == SourceLanguage::Verilog2005)
            && self.match_token(TokenKind::Genvar);
        let genvar: SmolStr = self.expect_identifier("generate loop variable")?.into();
        self.expect(TokenKind::Assign_)?;
        let init = self.parse_expression()?;
        self.expect(TokenKind::Semicolon)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::Semicolon)?;

        // The update is an assignment to the same genvar, per section 12.4.1.
        // A header that advances some other name would silently loop forever.
        let update_start = self.current_span();
        let (updated, update) = if self.language == SourceLanguage::SystemVerilog {
            // IEEE 1800-2017 27.4 permits both increment forms and
            // compound assignments, still on the one genvar identifier.
            let assignment = self.parse_digital_assignment_expression()?;
            let DigitalLValue::Identifier { name, .. } = assignment.target else {
                return Err(ParseError::expected(
                    "a single genvar identifier",
                    "a selected or compound target",
                    assignment.span,
                ));
            };
            (name, assignment.value)
        } else {
            let name = self.expect_identifier("generate loop variable")?.into();
            self.expect(TokenKind::Assign_)?;
            (name, self.parse_expression()?)
        };
        if updated != genvar {
            return Err(ParseError::new(
                ParseErrorKind::Expected {
                    expected: format!("an update of `{genvar}`"),
                    found: format!(
                        "an update of `{updated}`; IEEE 1364-2005 section 12.4.1 advances the \
                         loop's own genvar `{genvar}`"
                    ),
                },
                update_start,
            ));
        }
        self.expect(TokenKind::RParen)?;

        let body = self.parse_generate_block()?;
        Ok(GenerateConstruct::Loop(Box::new(GenerateLoop {
            declares_genvar,
            genvar,
            init,
            condition,
            update,
            body,
            span: start.extend(self.previous_span()),
        })))
    }

    fn parse_generate_conditional(&mut self) -> Result<GenerateConstruct, ParseError> {
        let start = self.current_span();
        self.advance(); // `if`
        self.expect(TokenKind::LParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;
        let then_block = self.parse_conditional_generate_block()?;
        let else_block = if self.match_token(TokenKind::Else) {
            Some(self.parse_conditional_generate_block()?)
        } else {
            None
        };
        Ok(GenerateConstruct::Conditional(Box::new(
            GenerateConditional {
                condition,
                then_block,
                else_block,
                span: start.extend(self.previous_span()),
            },
        )))
    }

    fn parse_generate_case(&mut self) -> Result<GenerateConstruct, ParseError> {
        let start = self.current_span();
        self.advance(); // `case`
        self.expect(TokenKind::LParen)?;
        let selector = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;

        let mut items = Vec::new();
        let mut default: Option<GenerateBlock> = None;
        while !self.check(TokenKind::Endcase) && !self.at_end() {
            if self.check(TokenKind::Default) {
                let default_span = self.current_span();
                self.advance();
                self.match_token(TokenKind::Colon);
                if default.is_some() {
                    return Err(ParseError::new(
                        ParseErrorKind::UnsupportedConstruct {
                            context: "generate case".to_string(),
                            found: "a second `default` arm; IEEE 1364-2005 section 12.4.2 \
                                    permits at most one"
                                .to_string(),
                        },
                        default_span,
                    ));
                }
                default = Some(self.parse_conditional_generate_block()?);
                continue;
            }

            let item_start = self.current_span();
            let mut labels = Vec::new();
            loop {
                labels.push(self.parse_expression()?);
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::Colon)?;
            let block = self.parse_conditional_generate_block()?;
            items.push(GenerateCaseItem {
                labels,
                block,
                span: item_start.extend(self.previous_span()),
            });
        }
        self.expect(TokenKind::Endcase)?;
        Ok(GenerateConstruct::Case(Box::new(GenerateCase {
            selector,
            items,
            default,
            span: start.extend(self.previous_span()),
        })))
    }

    fn parse_conditional_generate_block(&mut self) -> Result<GenerateBlock, ParseError> {
        let directly_nested = matches!(self.current().kind, TokenKind::If | TokenKind::Case);
        let mut block = self.parse_generate_block()?;
        block.directly_nested = directly_nested;
        Ok(block)
    }

    /// `begin [: name] <generate item>* end`, or one bare generate item.
    fn parse_generate_block(&mut self) -> Result<GenerateBlock, ParseError> {
        let start = self.current_span();
        let mut block = GenerateBlock {
            name: None,
            directly_nested: false,
            explicit_name: false,
            items: Box::new(Module::new("", start)),
            nested: Vec::new(),
            span: start,
        };

        block.items.language = self.language;
        // A null item is an empty branch. Retain it for block numbering.
        if self.match_token(TokenKind::Semicolon) {
            return Ok(block);
        }
        if !self.match_token(TokenKind::Begin) {
            // A single unblocked item: `if (WIDTH > 1) buf u (y, a);`
            self.parse_generate_block_item(&mut block)?;
            block.span = start.extend(self.previous_span());
            reject_declarations(&block.items)?;
            return Ok(block);
        }

        if self.match_token(TokenKind::Colon) {
            block.name = Some(self.expect_identifier("generate block name")?.into());
            block.explicit_name = true;
        }
        while !self.check(TokenKind::End) && !self.at_end() {
            self.parse_generate_block_item(&mut block)?;
        }
        self.expect(TokenKind::End)?;
        self.parse_end_label("generate block", block.name.as_deref())?;
        block.span = start.extend(self.previous_span());
        reject_declarations(&block.items)?;
        if !block.items.properties.is_empty() {
            super::scope_rules::reject_collisions_in(&block.items, &block.nested)?;
        }
        Ok(block)
    }

    /// One item inside a generate block: a nested construct, or a module item.
    fn parse_generate_block_item(&mut self, block: &mut GenerateBlock) -> Result<(), ParseError> {
        match self.current().kind {
            TokenKind::For | TokenKind::If | TokenKind::Case | TokenKind::Begin => {
                block.nested.push(self.parse_generate_construct()?);
            }
            // Generate regions do not nest; declarations and nested constructs do.
            TokenKind::Generate | TokenKind::Endgenerate => {
                return Err(ParseError::new(
                    ParseErrorKind::Expected {
                        expected: "a generate item".into(),
                        found: format!(
                            "`{}`; IEEE 1364-2005 section 12.4 nests generate constructs \
                             directly, without reopening a region",
                            self.current()
                                .text
                                .clone()
                                .unwrap_or_else(|| "generate".to_string())
                        ),
                    },
                    self.current_span(),
                ));
            }
            // IEEE 1364-2005 A.4.2: a generate block holds no `specify` block
            // or `specparam`.
            TokenKind::Specify => {
                return Err(self.unsupported_current("generate block item"));
            }
            _ if self.check_identifier_text("specparam") => {
                return Err(self.unsupported_current("generate block item"));
            }
            _ => {
                let mut items =
                    std::mem::replace(&mut block.items, Box::new(Module::new("", block.span)));
                let outcome = self.parse_module_item(&mut items);
                block.items = items;
                outcome?;
            }
        }
        Ok(())
    }
}

// ============================================================================
// Unrolling
// ============================================================================

/// Unroll every generate region of `module` into its item lists.
///
/// `next_process_id` is the parser's own counter, so a process copied out of a
/// loop body gets an identity no source-level process was given.
pub(super) fn expand(module: &mut Module, next_process_id: &mut u32) -> Result<(), ParseError> {
    if module.generates.is_empty()
        && module.hierarchical_names.is_empty()
        && !module.has_packed_targets()
        && !module.has_type_casts
    {
        return expand_instance_arrays(module);
    }
    let parameter_shapes = packed::prepare_parameters(module)?;
    let hierarchy = hierarchy::Bindings::new(module);
    let constructs = std::mem::take(&mut module.generates);
    let genvars: Vec<SmolStr> = module
        .genvars
        .iter()
        .flat_map(|declaration| declaration.names.iter().cloned())
        .collect();
    let constants = module_constants(module);

    let mut unroller = Unroller {
        aggregates: None,
        cast_types: packed::cast_types(module).or_else(|| module.sv_types.clone()),
        parameter_actual: false,
        array_targets: None,
        records: None,
        calls: None,
        package_name: None,
        packed: parameter_shapes,
        patterns: None,
        packed_error: Default::default(),
        genvar_names: genvars
            .iter()
            .map(|name| (name.clone(), name.clone()))
            .collect(),
        genvars,
        constants,
        queries_bits: module.queries_bits,
        query_types: module.sv_types.clone(),
        time_scale: module.time_scale,
        bindings: HashMap::new(),
        strings: HashMap::new(),
        module_name: None,
        scoped_names: HashMap::new(),
        scope_prefix: String::new(),
        next_process_id,
        hierarchy,
        scope_path: Vec::new(),
    };
    let mut expanded = Module::new(module.name.clone(), module.span);
    for construct in &constructs {
        unroller.construct(construct, "", &mut expanded)?;
    }
    if let Some(error) = unroller.packed_error.take() {
        return Err(error);
    }
    // Ordinary parameter reads have already been rewritten. Hierarchical
    // references still have unique temporary symbols until resolution.
    module.parameter_array_types = unroller.constants.parameter_array_types.clone();
    let parameters = std::mem::take(&mut unroller.packed);
    let generated_bounds = !expanded.localparams.is_empty()
        && (!expanded.packed_rows.is_empty() || module.pattern_targets.is_some());
    absorb(module, expanded);
    if generated_bounds {
        unroller.constants = module_constants(module);
    }
    expand_instance_arrays(module)?;
    if !unroller.hierarchy.authored.is_empty() {
        unroller.rewrite_items(module);
        let (resolved, pending) = unroller.hierarchy.resolve()?;
        module.pending_hierarchical_references = pending;
        unroller.hierarchy.authored.clear();
        // Rewrite only these aliases before substituting their resolved
        // names. A second pass over the parameter itself would turn an
        // already flattened part select into another row selection.
        if !parameters.is_empty() {
            for (symbol, name) in &resolved {
                if let Some(shape) = parameters.get(name) {
                    unroller.packed.insert(symbol.clone(), shape.clone());
                }
            }
            if !unroller.packed.is_empty() {
                unroller.rewrite_items(module);
                if let Some(error) = unroller.packed_error.take() {
                    return Err(error);
                }
                unroller.packed.clear();
            }
        }
        unroller.scoped_names = resolved;
        unroller.rewrite_items(module);
    }
    packed::prepare_routine_patterns(module)?;
    if module.has_packed_targets() {
        unroller.flatten_packed(module)?;
    }
    module.hierarchical_scopes = unroller.hierarchy.scopes;
    scope::sort_analog_items(module);
    Ok(())
}

/// Whether the module declares an array of instances outside a generate
/// region, which expansion must still unroll.
pub(super) fn declares_instance_arrays(module: &Module) -> bool {
    !module.gate_arrays.is_empty()
        || module.instances.iter().any(|instance| {
            matches!(
                instance.array,
                Some(crate::ast::InstanceArray::Range { .. })
            )
        })
}

/// Replace each array of instances with one instance per element (IEEE
/// 1364-2005 section 12.1.2), named `u[3]` after its index as `%m` prints it.
///
/// The bounds are constants of this module, so a parameter override reaches
/// them through the same re-expansion a generate region takes. Each element
/// keeps the array's connections and its position in the array; elaboration
/// takes its slice of each once the port widths are known (section 12.1.3).
fn expand_instance_arrays(module: &mut Module) -> Result<(), ParseError> {
    if !declares_instance_arrays(module) {
        return Ok(());
    }
    let constants = module_constants(module);
    super::gate_arrays::expand(module, &constants)?;
    let bound =
        |expression: &Expression| match crate::canonical_ir::digital_lower::elaboration_constant(
            expression,
            &constants,
            module.time_scale,
        ) {
            Some(crate::numeric_literal::NumericLiteralValue::Integer(value)) => Ok(value),
            _ => Err(ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "instance array range".to_string(),
                    found: "an expression this compiler cannot fold to a constant; IEEE \
                            1364-2005 section 12.1.2 bounds an array of instances by constant \
                            expressions"
                        .to_string(),
                },
                expression.span(),
            )),
        };
    let mut instances = Vec::with_capacity(module.instances.len());
    for instance in std::mem::take(&mut module.instances) {
        let Some(crate::ast::InstanceArray::Range {
            left,
            right,
            by_size,
        }) = &instance.array
        else {
            instances.push(instance);
            continue;
        };
        let right = bound(right)?;
        let (left, right) = if *by_size {
            crate::ast::ArrayDimension::size_bounds(right).ok_or_else(|| {
                ParseError::expected(
                    "a positive instance count",
                    right.to_string(),
                    instance.span,
                )
            })?
        } else {
            (bound(left)?, right)
        };
        let count = u128::from(left.abs_diff(right)) + 1;
        let Some(count) = u32::try_from(count).ok().filter(|count| *count <= 1 << 16) else {
            return Err(ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "instance array range".to_string(),
                    found: format!("{count} instances, more than this compiler elaborates"),
                },
                instance.span,
            ));
        };
        let step = if left >= right { -1 } else { 1 };
        for position in 0..count {
            let index = left + step * i64::from(position);
            let mut element = instance.clone();
            element.name = format!("{}[{index}]", instance.name).into();
            element.array = Some(crate::ast::InstanceArray::Element { position, count });
            instances.push(element);
        }
    }
    module.instances = instances;
    Ok(())
}

/// Fold every comparison of two strings to the integer it denotes.
///
/// A string parameter has no run-time slot: its value is fixed when the module
/// is elaborated, so `mode == "half"` is `1` or `0` once `values` gives each
/// string parameter's value. The same exhaustive substitution that binds a
/// genvar reaches every expression of the module, and a local declaration of
/// the same name hides the parameter as it hides a genvar. The same pass gives
/// `$simparam$str("module")` the module's name.
pub(super) fn substitute_string_parameters(module: &mut Module, values: HashMap<SmolStr, SmolStr>) {
    let mut hierarchy = hierarchy::Bindings::new(module);
    // The parser bound the authored hierarchical names already.
    hierarchy.authored.clear();
    let mut next_process_id = 0;
    let mut unroller = Unroller {
        aggregates: None,
        cast_types: None,
        parameter_actual: false,
        array_targets: None,
        records: None,
        calls: None,
        package_name: None,
        packed: Default::default(),
        patterns: None,
        packed_error: Default::default(),
        genvars: Vec::new(),
        genvar_names: HashMap::new(),
        constants: module_constants(module),
        queries_bits: false,
        query_types: None,
        time_scale: module.time_scale,
        bindings: HashMap::new(),
        strings: values,
        module_name: Some(module.name.clone()),
        scoped_names: HashMap::new(),
        scope_prefix: String::new(),
        next_process_id: &mut next_process_id,
        hierarchy,
        scope_path: Vec::new(),
    };
    unroller.rewrite_items(module);
}

fn module_constants(module: &Module) -> crate::semantic::DigitalConstants {
    crate::semantic::DigitalConstants::from_module(module)
}

/// Move every item of `expanded` onto `module`.
///
/// Declarations are collected before name resolution; digital processes keep
/// separate identities. Analog blocks retain source order across the boundary
/// between generated and directly authored statements.
fn absorb(module: &mut Module, expanded: Module) {
    module.packed_rows.extend(expanded.packed_rows);
    module.digital_nets.extend(expanded.digital_nets);
    module.net_delays.extend(expanded.net_delays);
    module.digital_variables.extend(expanded.digital_variables);
    module.variables.extend(expanded.variables);
    module.localparams.extend(expanded.localparams);
    module.genvars.extend(expanded.genvars);
    module.branches.extend(expanded.branches);
    module.functions.extend(expanded.functions);
    module.nets.extend(expanded.nets);
    module.instances.extend(expanded.instances);
    module.defparams.extend(expanded.defparams);
    module
        .continuous_assigns
        .extend(expanded.continuous_assigns);
    module.gate_arrays.extend(expanded.gate_arrays);
    module.digital_processes.extend(expanded.digital_processes);
    module.properties.extend(expanded.properties);
    module.digital_routines.extend(expanded.digital_routines);
    for (slot, generated) in [
        (&mut module.analog_block, expanded.analog_block),
        (&mut module.analog_initial, expanded.analog_initial),
        (&mut module.analog_final, expanded.analog_final),
    ] {
        if let Some(generated) = generated {
            Parser::merge_analog_block(slot, generated);
        }
    }
}

/// Use the same lexical scopes and lvalue traversal as generated routines.
/// Only names free in the function need binding in the declaring package.
pub(crate) fn bind_package_routine(
    routine: &mut DigitalRoutine,
    qualify: impl FnMut(&mut SmolStr, bool),
) {
    let qualify = std::cell::RefCell::new(qualify);
    let bind = |name: &mut SmolStr, cast: bool| qualify.borrow_mut()(name, cast);
    let mut id = 0;
    let mut resolver = Unroller::for_bindings(&mut id);
    resolver.package_name = Some(&bind);
    resolver.substitute_routine(routine);
}

pub(crate) fn rewrite_record_accesses(module: &mut Module, access: &RecordAccess) {
    let mut id = 0;
    let mut resolver = Unroller::for_bindings(&mut id);
    resolver.records = Some(access);
    resolver.rewrite_items(module);
}

pub(crate) fn rewrite_record_routine(routine: &mut DigitalRoutine, access: &RecordAccess) {
    let mut id = 0;
    let mut resolver = Unroller::for_bindings(&mut id);
    resolver.records = Some(access);
    resolver.substitute_routine(routine);
}

impl Unroller<'_> {
    fn flatten_packed(&mut self, module: &mut Module) -> Result<(), ParseError> {
        self.packed = packed::flatten(module, &self.constants)?;
        if let Some(targets) = &module.pattern_targets {
            targets.check_order(&module.typedefs)?;
        }
        self.patterns = module
            .pattern_targets
            .take()
            .map(packed::LocalPatterns::new);
        self.scoped_names.clear();
        self.rewrite_items(module);
        if let Some(error) = self.packed_error.take() {
            packed::record_error(module, error)?;
        }
        Ok(())
    }
}

/// A named type can introduce packed axes after generate expansion, once
/// package aliases or the types of generated objects have been resolved.
pub(crate) fn flatten_typed_objects(module: &mut Module) -> Result<(), ParseError> {
    packed::prepare_parameters(module)?;
    if !module.has_packed_targets() {
        return Ok(());
    }
    let mut id = 0;
    let mut resolver = Unroller::for_bindings(&mut id);
    resolver.time_scale = module.time_scale;
    resolver.constants = module_constants(module);
    resolver.query_types = module.sv_types.clone();
    resolver.flatten_packed(module)
}

pub(crate) fn rewrite_aggregate_accesses(
    module: &mut Module,
    bindings: &Access<'_>,
    rows: HashMap<SmolStr, (crate::semantic::VectorBounds, crate::semantic::VectorBounds)>,
) -> Result<(), crate::error::SemanticError> {
    let mut id = 0;
    let mut resolver = Unroller::for_bindings(&mut id);
    resolver.aggregates = Some(bindings);
    resolver.packed = rows
        .into_iter()
        .map(|(name, (rows, columns))| (name, packed::Shape::pair(rows, columns)))
        .chain(bindings.packed_members())
        .collect();
    resolver.cast_types = packed::cast_types(module);
    if !resolver.packed.is_empty() || resolver.cast_types.is_some() {
        resolver.time_scale = module.time_scale;
        resolver.constants = module_constants(module);
    }
    resolver.rewrite_items(module);
    if let Some(error) = resolver.packed_error.into_inner() {
        return Err(crate::error::SemanticError::new(
            crate::error::SemanticErrorKind::SvPackage(error.to_string()),
            error.span,
        ));
    }
    Ok(())
}

impl<'a> Unroller<'a> {
    fn for_bindings(next_process_id: &'a mut u32) -> Self {
        Unroller {
            aggregates: None,
            cast_types: None,
            parameter_actual: false,
            array_targets: None,
            records: None,
            calls: None,
            package_name: None,
            packed: Default::default(),
            patterns: None,
            packed_error: Default::default(),
            genvars: Vec::new(),
            genvar_names: HashMap::new(),
            constants: Default::default(),
            queries_bits: false,
            query_types: None,
            time_scale: Default::default(),
            bindings: HashMap::new(),
            strings: HashMap::new(),
            module_name: None,
            scoped_names: HashMap::new(),
            scope_prefix: String::new(),
            next_process_id,
            hierarchy: Default::default(),
            scope_path: Vec::new(),
        }
    }
}

struct Unroller<'a> {
    aggregates: Option<&'a Access<'a>>,
    cast_types: Option<std::sync::Arc<SvTypes>>,
    parameter_actual: bool,
    // Only needed while binding whole parameter arrays to unpacked storage.
    array_targets: Option<std::collections::HashSet<SmolStr>>,
    records: Option<&'a RecordAccess>,
    calls: Option<&'a calls::Bindings<'a>>,
    package_name: Option<&'a dyn Fn(&mut SmolStr, bool)>,
    packed: HashMap<SmolStr, packed::Shape>,
    patterns: Option<packed::LocalPatterns>,
    packed_error: std::cell::RefCell<Option<ParseError>>,
    /// Names declared `genvar`, so a loop over anything else is refused.
    genvars: Vec<SmolStr>,
    genvar_names: HashMap<SmolStr, SmolStr>,
    constants: crate::semantic::DigitalConstants,
    queries_bits: bool,
    query_types: Option<std::sync::Arc<SvTypes>>,
    time_scale: crate::time_scale::ModuleTimeScale,
    /// The genvars currently bound, innermost loop last.
    bindings: HashMap<SmolStr, i64>,
    /// String parameters and their values, for folding comparisons.
    strings: HashMap<SmolStr, SmolStr>,
    /// The elaborated module's name, the value of `$simparam$str("module")`;
    /// `None` while the parser unrolls generate regions.
    module_name: Option<SmolStr>,
    /// Concrete names of declarations in enclosing generate scopes.
    scoped_names: HashMap<SmolStr, SmolStr>,
    scope_prefix: String,
    next_process_id: &'a mut u32,
    hierarchy: hierarchy::Bindings,
    scope_path: Vec<hierarchy::ScopeKey>,
}

impl Unroller<'_> {
    fn construct(
        &mut self,
        construct: &GenerateConstruct,
        prefix: &str,
        out: &mut Module,
    ) -> Result<(), ParseError> {
        let mut expanded = Module::new("", construct.span());
        self.construct_items(construct, prefix, &mut expanded)?;
        // A complete construct is one ordered group. Never sort its repeated
        // statements by source offset: every loop iteration has the same spans.
        scope::group_analog_items(&mut expanded, construct.span());
        absorb(out, expanded);
        Ok(())
    }

    fn construct_items(
        &mut self,
        construct: &GenerateConstruct,
        prefix: &str,
        out: &mut Module,
    ) -> Result<(), ParseError> {
        match construct {
            GenerateConstruct::Loop(loop_) => self.unroll_loop(loop_, prefix, out),
            GenerateConstruct::Conditional(conditional) => {
                let taken = if self.value(&conditional.condition, "generate if condition")? != 0 {
                    Some(&conditional.then_block)
                } else {
                    conditional.else_block.as_ref()
                };
                match taken {
                    Some(block) => self.block(block, prefix, out),
                    None => Ok(()),
                }
            }
            GenerateConstruct::Case(case) => {
                let selector = self.value(&case.selector, "generate case selector")?;
                for item in &case.items {
                    for label in &item.labels {
                        if self.value(label, "generate case item")? == selector {
                            return self.block(&item.block, prefix, out);
                        }
                    }
                }
                match &case.default {
                    Some(block) => self.block(block, prefix, out),
                    None => Ok(()),
                }
            }
            GenerateConstruct::Block(block) => self.block(block, prefix, out),
        }
    }

    fn unroll_loop(
        &mut self,
        loop_: &GenerateLoop,
        prefix: &str,
        out: &mut Module,
    ) -> Result<(), ParseError> {
        let genvar = if loop_.declares_genvar {
            loop_.genvar.clone()
        } else {
            self.genvar_names
                .get(&loop_.genvar)
                .cloned()
                .unwrap_or_else(|| loop_.genvar.clone())
        };
        if !loop_.declares_genvar && !self.genvars.contains(&genvar) {
            return Err(ParseError::new(
                ParseErrorKind::Expected {
                    expected: "a declared genvar".into(),
                    found: format!(
                        "a loop over `{}`, which is not declared `genvar`; IEEE 1364-2005 \
                         section 12.1.3.2 makes the index of a generate loop a genvar",
                        loop_.genvar
                    ),
                },
                loop_.span,
            ));
        }
        // Source preparation gives unnamed blocks their standard genblk name.
        // The block name plus
        // the index is what distinguishes one iteration's items from the next's.
        // Without it two iterations would produce two instances of one name.
        let Some(block_name) = &loop_.body.name else {
            return Err(ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "generate for".to_string(),
                    found: "an unnamed generate block; IEEE 1364-2005 section 12.4.1 names it, \
                            and the name with the index is what tells one iteration's items \
                            from another's"
                        .to_string(),
                },
                loop_.body.span,
            ));
        };

        // Reusing the very same index in a nested loop is illegal. A new
        // declaration in the header instead shadows the outer binding.
        if !loop_.declares_genvar && self.bindings.contains_key(&genvar) {
            return Err(ParseError::new(
                ParseErrorKind::Expected {
                    expected: "distinct genvars for nested loops".into(),
                    found: format!(
                        "a nested loop reusing the genvar `{}`; give the inner loop its own, \
                         so every reference names one index",
                        loop_.genvar
                    ),
                },
                loop_.span,
            ));
        }

        let index = self.genvar_assignment(&loop_.init, "generate for initial value")?;
        let shadows = if loop_.declares_genvar {
            self.hide(vec![genvar.clone()])
        } else {
            Vec::new()
        };
        let result = self.unroll_steps(loop_, prefix, out, genvar, block_name, index);
        self.restore(shadows);
        result
    }

    fn unroll_steps(
        &mut self,
        loop_: &GenerateLoop,
        prefix: &str,
        out: &mut Module,
        genvar: SmolStr,
        block_name: &SmolStr,
        mut index: i64,
    ) -> Result<(), ParseError> {
        let mut visited = std::collections::HashSet::new();
        let mut iterations = 0usize;
        loop {
            self.bindings.insert(genvar.clone(), index);
            let keep_going = self.value(&loop_.condition, "generate for condition")? != 0;
            if !keep_going {
                self.bindings.remove(&genvar);
                return Ok(());
            }
            if !visited.insert(index) {
                return Err(ParseError::new(
                    ParseErrorKind::InvalidParameter(format!(
                        "The generate loop gives genvar the value {index} twice; each pass must \
                         give it a new value."
                    )),
                    loop_.span,
                ));
            }
            iterations += 1;
            if iterations > crate::compile_stack::unroll_limit() {
                self.bindings.remove(&genvar);
                return Err(ParseError::new(
                    ParseErrorKind::UnsupportedConstruct {
                        context: "generate for".to_string(),
                        found: "more iterations than this computer's memory holds; a loop \
                                whose update never reaches its bound describes an infinite design"
                            .to_owned(),
                    },
                    loop_.span,
                ));
            }

            let iteration_prefix = format!("{prefix}{block_name}[{index}].");
            // The body's own name is already in the prefix, so the block is
            // expanded as if unnamed: naming it twice would produce
            // `bit_slice[3].bit_slice.stage`.
            let mut body = loop_.body.clone();
            if body.items.declared_names().contains(&loop_.genvar) {
                return Err(ParseError::new(
                    ParseErrorKind::InvalidParameter(format!(
                        "The generated scope declares `{}` again, which its loop already declares; \
                         rename it.",
                        loop_.genvar
                    )),
                    body.span,
                ));
            }
            body.items.localparams.insert(
                0,
                hierarchy::iteration_parameter(&loop_.genvar, index, loop_.span),
            );
            self.scope_path.push(hierarchy::ScopeKey {
                name: block_name.clone(),
                index: Some(index),
            });
            self.block_contents(&body, &iteration_prefix, out)?;
            self.scope_path.pop();

            index = self.genvar_assignment(&loop_.update, "generate for update")?;
            self.bindings.remove(&genvar);
        }
    }

    /// Expand one block, qualifying its contents by the block's own name.
    fn block(
        &mut self,
        block: &GenerateBlock,
        prefix: &str,
        out: &mut Module,
    ) -> Result<(), ParseError> {
        match &block.name {
            Some(name) => {
                self.scope_path.push(hierarchy::ScopeKey {
                    name: name.clone(),
                    index: None,
                });
                let result = self.block_contents(block, &format!("{prefix}{name}."), out);
                self.scope_path.pop();
                result
            }
            None => self.block_contents(block, prefix, out),
        }
    }

    fn block_contents(
        &mut self,
        block: &GenerateBlock,
        prefix: &str,
        out: &mut Module,
    ) -> Result<(), ParseError> {
        let target = out;
        let mut expanded = Module::new("", block.span);
        let out = &mut expanded;
        reject_declarations(&block.items)?;
        let local_names = self.hierarchy.register_scope(
            &self.scope_path,
            prefix,
            &block.items,
            block.explicit_name,
        );
        let constants_len = self.constants.definitions.len();
        let genvars_len = self.genvars.len();
        let previous_prefix = std::mem::replace(&mut self.scope_prefix, prefix.to_string());
        let mut shadows = Vec::new();
        for (name, qualified) in local_names {
            let previous = self.scoped_names.insert(name.clone(), qualified);
            shadows.push((name, previous));
        }
        let genvar_shadows = block
            .items
            .genvars
            .iter()
            .flat_map(|declaration| &declaration.names)
            .map(|name| {
                let previous = self
                    .genvar_names
                    .insert(name.clone(), self.scoped_names[name].clone());
                (name.clone(), previous)
            })
            .collect::<Vec<_>>();
        self.expand_items(&block.items, out, true);
        for (name, inner) in &block.items.packed_rows {
            let mut qualified = name.clone();
            self.rename(&mut qualified);
            if self.packed.contains_key(&qualified) {
                continue; // A generated localparam was sized before its first use.
            }
            let mut ranges = inner.clone();
            for axis in &mut ranges {
                self.substitute(&mut axis.msb);
                self.substitute(&mut axis.lsb);
            }
            out.packed_rows.insert(qualified, ranges);
        }
        if let Some(bindings) = self
            .query_types
            .as_deref()
            .and_then(|t| t.generated_nettypes.as_deref())
        {
            for net in &mut out.digital_nets {
                if let Some(target) = &net.nettype
                    && let Some(bound) = bindings.get(&target.span)
                {
                    if !net.kind.bound_nettype()
                        && let Some(range) = &net.range
                    {
                        return Err(ParseError::new(
                            ParseErrorKind::SvRefused(
                                "a user-defined nettype cannot take packed dimensions".into(),
                            ),
                            range.span,
                        ));
                    }
                    bound.apply(net, &mut out.packed_rows);
                }
            }
        }

        // A nested condition can query the type of a generated object or
        // function. Use the qualified declarations with this iteration's
        // bindings. The generated path still prohibits a constant call.
        let queries = self.queries_bits && !block.nested.is_empty();
        let functions_len = self.constants.functions.len();
        if queries {
            self.constants.objects.add_objects(out, true);
            for routine in &out.digital_routines {
                if let Some(function) = crate::semantic::packages::type_parameters::query_function(
                    routine,
                    self.query_types.as_deref(),
                ) {
                    std::sync::Arc::make_mut(&mut self.constants.functions).push(function);
                }
            }
        }
        for nested in &block.nested {
            self.construct(nested, prefix, out)?;
        }
        if queries {
            if self.constants.functions.len() != functions_len {
                std::sync::Arc::make_mut(&mut self.constants.functions).truncate(functions_len);
            }
            self.constants.objects.remove_generated(
                shadows
                    .iter()
                    .filter_map(|(name, _)| self.scoped_names.get(name)),
            );
        }
        scope::sort_analog_items(out);
        absorb(target, expanded);
        self.constants.definitions.truncate(constants_len);
        self.genvars.truncate(genvars_len);
        self.scope_prefix = previous_prefix;
        for (name, previous) in genvar_shadows {
            if let Some(previous) = previous {
                self.genvar_names.insert(name, previous);
            } else {
                self.genvar_names.remove(&name);
            }
        }
        for (name, previous) in shadows.into_iter().rev() {
            if let Some(previous) = previous {
                self.scoped_names.insert(name, previous);
            } else {
                self.scoped_names.remove(&name);
            }
        }
        Ok(())
    }

    fn expand_items(&mut self, items: &Module, out: &mut Module, fresh_processes: bool) {
        self.expand_scoped_declarations(items, out, fresh_processes);
        for declaration in &items.digital_nets {
            let mut copy = declaration.clone();
            if let Some(range) = &mut copy.range {
                self.substitute(&mut range.msb);
                self.substitute(&mut range.lsb);
            }
            self.substitute_digital_items(&mut copy.items);
            out.digital_nets.push(copy);
        }
        for net_delay in &items.net_delays {
            let mut copy = net_delay.clone();
            self.rename(&mut copy.name);
            for value in &mut copy.delay.values {
                self.substitute(value);
            }
            out.net_delays.push(copy);
        }
        for declaration in &items.nets {
            let mut copy = declaration.clone();
            for name in &mut copy.names {
                self.rename(name);
            }
            if let Some(range) = &mut copy.range {
                self.substitute(&mut range.msb);
                self.substitute(&mut range.lsb);
            }
            for (name, dimensions) in &mut copy.dimensions {
                self.rename(name);
                for dimension in dimensions {
                    self.substitute(&mut dimension.start);
                    self.substitute(&mut dimension.end);
                }
            }
            out.nets.push(copy);
        }

        for assignment in &items.defparams {
            let mut copy = assignment.clone();
            for (_, index) in &mut copy.indices {
                self.substitute(index);
            }
            self.substitute(&mut copy.value);
            copy.origin = Some(self.scope_path.clone());
            out.defparams.push(copy);
        }

        for instance in &items.instances {
            let mut copy = instance.clone();
            self.rename(&mut copy.name);
            for connection in &mut copy.connections {
                match connection {
                    Connection::Ordered { signal, .. } | Connection::Named { signal, .. } => {
                        if let Some(expression) = signal {
                            if let Some(access) = self.records {
                                access.allow_whole(expression);
                            }
                            self.substitute(expression);
                        }
                    }
                }
            }
            for override_ in &mut copy.parameters {
                // Bind references in the caller, but defer assignment-pattern
                // keys until the callee's formal dimensions are available.
                self.parameter_actual = true;
                self.substitute_array_operand(&mut override_.value);
                self.parameter_actual = false;
                if let Some(ty) = &mut override_.data_type {
                    self.substitute_type(ty);
                }
            }
            for (_, ty) in &mut copy.type_arguments {
                self.substitute_type(ty);
            }
            if let Some(crate::ast::InstanceArray::Range { left, right, .. }) = &mut copy.array {
                self.substitute(left);
                self.substitute(right);
            }
            out.instances.push(copy);
        }

        for assignment in &items.continuous_assigns {
            let mut copy = assignment.clone();
            if let Some(access) = self.records {
                access.assignment(&copy.target, &mut copy.value);
            }
            if let Some(access) = self.aggregates {
                access.assignment(&copy.target, &mut copy.value);
            }
            if !self.packed.is_empty() {
                self.packed_assignment(&copy.target, &mut copy.value);
            }
            self.substitute_lvalue(&mut copy.target);
            self.substitute_assignment_value(&copy.target, &mut copy.value);
            for value in copy.delay.iter_mut().flat_map(|delay| &mut delay.values) {
                self.substitute(value);
            }
            out.continuous_assigns.push(copy);
        }

        for array in &items.gate_arrays {
            let mut copy = array.clone();
            for expression in copy
                .terminals
                .iter_mut()
                .chain([&mut copy.left, &mut copy.right])
                .chain(copy.delay.iter_mut().flat_map(|delay| &mut delay.values))
            {
                self.substitute(expression);
            }
            out.gate_arrays.push(copy);
        }

        for property in &items.properties {
            let mut copy = property.clone();
            let scope = self.scope_prefix.trim_end_matches('.');
            if !scope.is_empty() {
                copy.generate_scope = Some(scope.into());
            }
            self.rename(&mut copy.clock.name);
            for expr in copy
                .disable
                .iter_mut()
                .chain(&mut copy.antecedent)
                .chain(std::iter::once(&mut copy.consequent))
            {
                self.substitute(expr);
            }
            if let Some(action) = &mut copy.failure {
                self.substitute_statement(action, true);
            }
            out.properties.push(copy);
        }
        for process in &items.digital_processes {
            let mut copy = process.clone();
            if fresh_processes {
                copy.id = DigitalProcessId(*self.next_process_id);
                *self.next_process_id += 1;
            }
            // The enclosing generate blocks, which `%m` names (section
            // 12.4): the prefix that qualifies the block's declarations.
            let scope = self.scope_prefix.trim_end_matches('.');
            if !scope.is_empty() {
                copy.generate_scope = Some(scope.into());
            }
            self.substitute_statement(
                &mut copy.body,
                items.language == SourceLanguage::SystemVerilog,
            );
            out.digital_processes.push(copy);
        }

        // A task or function a generate block declares belongs to the block,
        // as its nets do: it is copied out under the block's qualified name,
        // with the block's names and the loop's genvar bound in its body.
        for routine in &items.digital_routines {
            let mut copy = routine.clone();
            if !self.scope_path.is_empty() {
                let segments = self
                    .scope_path
                    .iter()
                    .map(|key| match key.index {
                        Some(index) => format!("{}[{index}]", key.name).into(),
                        None => key.name.clone(),
                    })
                    .chain([copy.name.clone()])
                    .collect();
                copy.generated_path = Some(segments);
            }
            self.rename(&mut copy.name);
            self.substitute_routine(&mut copy);
            out.digital_routines.push(copy);
        }
    }

    fn substitute_type(&self, spec: &mut crate::ast::SvTypeSpec) {
        if let crate::ast::SvTypeSpec::PackedAlias(_, axes) = spec {
            for axis in axes {
                self.substitute(&mut axis.msb);
                self.substitute(&mut axis.lsb);
            }
        } else if let crate::ast::SvTypeSpec::Integral(ty) = spec {
            for range in ty.range.iter_mut().chain(&mut ty.inner) {
                self.substitute(&mut range.msb);
                self.substitute(&mut range.lsb);
            }
            if let Some(group) = &mut ty.aggregate {
                for field in &mut std::sync::Arc::make_mut(group).fields {
                    for range in &mut field.packed {
                        self.substitute(&mut range.msb);
                        self.substitute(&mut range.lsb);
                    }
                    self.substitute_type(&mut field.ty);
                }
            }
        }
    }

    /// Bind the enclosing block's names in a routine copied out of it. The
    /// routine's own arguments and variables shadow them; its name does not,
    /// because a function's result variable is the function's own name.
    fn substitute_routine(&mut self, routine: &mut crate::ast::DigitalRoutine) {
        if let crate::ast::DigitalRoutineKind::Function(ty) = &mut routine.kind {
            self.substitute_range(&mut ty.range);
        }
        let sv = routine.language == SourceLanguage::SystemVerilog;
        let first = routine
            .arguments
            .first()
            .map_or(routine.span, |arg| arg.span);
        // Bind defaults and inherited types in the declaring scope. Only
        // inline SV ranges may refer to earlier argument declarations.
        for argument in &mut routine.arguments {
            if !sv || !argument.range_reads_formals(first) {
                self.substitute_range(&mut argument.ty.range);
            }
            if let Some(value) = &mut argument.default {
                self.substitute(value);
            }
        }
        let mut shadows = Vec::with_capacity(routine.arguments.len());
        for group in routine
            .arguments
            .chunk_by_mut(DigitalRoutineArgument::shares_range)
        {
            if sv && group[0].range_reads_formals(first) {
                for argument in &mut *group {
                    self.substitute_range(&mut argument.ty.range);
                }
            }
            shadows.extend(group.iter().map(|arg| self.hide_name(arg.name.clone())));
        }
        if self.patterns.is_some() && matches!(routine.kind, DigitalRoutineKind::Function(_)) {
            shadows.push(self.hide_name(routine.name.clone()));
        }
        self.bind_routine_patterns(routine);
        let shadows = self.substitute_locals(
            shadows,
            &mut routine.variables,
            &mut routine.digital_variables,
            sv,
        );
        self.substitute_statement(&mut routine.body, sv);
        if let Some(patterns) = &mut self.patterns {
            patterns.result = None;
        }
        self.restore(shadows);
    }

    fn constant_environment(&self, span: Span) -> crate::semantic::DigitalConstants {
        let mut environment = self.constants.clone();
        environment
            .definitions
            .retain(|parameter| !self.bindings.contains_key(&parameter.name));
        for (name, value) in &self.bindings {
            environment.definitions.push(ParameterDecl {
                is_given: false,
                param_type: ParamType::Integer,
                type_is_explicit: true,
                sv_type: None,
                sv_integral: None,
                signedness: None,
                packed_range: None,
                name: name.clone(),
                dimensions: Vec::new(),
                default: Some(Expression::Number(NumberLit {
                    value: *value as f64,
                    raw: format!("32'sb{:032b}", *value as i32 as u32).into(),
                    span,
                })),
                range: None,
                units: None,
                description: None,
                attributes: Vec::new(),
                span,
            });
        }
        environment
    }

    /// A genvar initializer/update has the assignment context of an integer.
    fn genvar_assignment(&self, expression: &Expression, context: &str) -> Result<i64, ParseError> {
        let mut expression = expression.clone();
        self.substitute(&mut expression);
        let declaration = ParameterDecl {
            is_given: false,
            param_type: ParamType::Integer,
            type_is_explicit: true,
            sv_type: None,
            sv_integral: None,
            signedness: None,
            packed_range: None,
            name: "$generate_index".into(),
            dimensions: Vec::new(),
            default: Some(expression.clone()),
            range: None,
            units: None,
            description: None,
            attributes: Vec::new(),
            span: expression.span(),
        };
        let literal = crate::canonical_ir::digital_lower::parameter_override_literal(
            &declaration,
            &self.constant_environment(expression.span()),
            self.time_scale,
        )
        .map_err(|detail| {
            ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: context.into(),
                    found: detail,
                },
                expression.span(),
            )
        })?;
        self.value(&literal, context)
    }

    /// The constant value of an elaboration-time expression.
    fn value(&self, expression: &Expression, context: &str) -> Result<i64, ParseError> {
        let mut expression = expression.clone();
        self.substitute(&mut expression);
        let environment = self.constant_environment(expression.span());
        crate::canonical_ir::digital_lower::elaboration_constant(
            &expression,
            &environment,
            self.time_scale,
        )
        .and_then(|value| match value {
            crate::numeric_literal::NumericLiteralValue::Integer(value) => Some(value),
            crate::numeric_literal::NumericLiteralValue::Real(_) => None,
        })
        .ok_or_else(|| {
            ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: context.to_string(),
                    found: "an expression this compiler cannot fold to a constant; IEEE \
                            1364-2005 section 12.4 elaborates a generate region from constants, \
                            so its bounds and conditions may name only literals, this module's \
                            own parameters and localparams, and an enclosing genvar"
                        .to_string(),
                },
                expression.span(),
            )
        })
    }

    fn rename(&self, name: &mut SmolStr) {
        if self.bind_hierarchical_reference(name) {
            return;
        }
        if let Some(qualified) = self.scoped_names.get(name) {
            *name = qualified.clone();
        } else if let Some(qualify) = self.package_name {
            qualify(name, false);
        }
    }

    /// The string a comparison operand denotes: a literal, or a string
    /// parameter no local declaration hides.
    fn string_value<'e>(&'e self, expression: &'e Expression) -> Option<&'e str> {
        match expression {
            Expression::StringLit(literal) => Some(literal.value.as_str()),
            Expression::Identifier(identifier) => {
                self.strings.get(&identifier.name).map(SmolStr::as_str)
            }
            _ => None,
        }
    }

    /// Bind scoped net names and replace bound genvars with their values.
    fn substitute(&self, expression: &mut Expression) {
        match expression {
            Expression::Identifier(identifier) => {
                self.rename(&mut identifier.name);
                if let Some(value) = self.bindings.get(&identifier.name) {
                    *expression = Expression::Number(NumberLit {
                        value: *value as f64,
                        raw: format!("32'sb{:032b}", *value as i32 as u32).into(),
                        span: identifier.span,
                    });
                }
            }
            Expression::Binary(binary) => {
                self.substitute(&mut binary.left);
                self.substitute(&mut binary.right);
                let folded = match binary.op {
                    op @ (BinaryOp::Eq | BinaryOp::Ne) => self
                        .string_value(&binary.left)
                        .zip(self.string_value(&binary.right))
                        .map(|(left, right)| u8::from((left == right) == (op == BinaryOp::Eq))),
                    _ => None,
                };
                if let Some(value) = folded {
                    let span = binary.span;
                    *expression = Expression::Number(NumberLit {
                        value: f64::from(value),
                        raw: value.to_string().into(),
                        span,
                    });
                }
            }
            Expression::Unary(unary) => self.substitute(&mut unary.operand),
            Expression::Conditional(conditional) => {
                self.substitute(&mut conditional.condition);
                self.substitute(&mut conditional.then_expr);
                self.substitute(&mut conditional.else_expr);
            }
            Expression::Call(call) => {
                self.rename(&mut call.name);
                self.qualify_noise_label(call);
                for argument in &mut call.args {
                    self.substitute(argument);
                }
                if let Some(calls) = self.calls {
                    calls.bind(self, &call.name, &mut call.args, call.span);
                }
            }
            Expression::SystemFunction(function) => {
                if function.name == "$limit"
                    && let Some(Expression::StringLit(selector)) = function.args.get_mut(1)
                {
                    self.rename(&mut selector.value);
                }
                if let Some(access) = self.aggregates {
                    access.query(function);
                }
                if let Some(access) = self.records {
                    access.query(function);
                }
                if !self.packed.is_empty() {
                    if self.array_parameter_query(function) {
                        return;
                    }
                    self.flatten_query(function);
                }
                for argument in &mut function.args {
                    self.substitute(argument);
                }
                // `$simparam$str("module")` is the enclosing module's name,
                // fixed at elaboration like a string parameter's value.
                if let Some(module_name) = &self.module_name
                    && function.name == "$simparam$str"
                    && matches!(
                        function.args.as_slice(),
                        [Expression::StringLit(query)] if query.value == "module"
                    )
                {
                    *expression = Expression::StringLit(StringLit {
                        value: module_name.clone(),
                        span: function.span,
                    });
                }
            }
            Expression::ArrayAccess(access) => {
                self.rename(&mut access.array);
                for child in access.children_mut() {
                    self.substitute(child);
                }
            }
            Expression::ArrayLiteral(literal) => {
                for element in &mut literal.elements {
                    self.substitute_concat_element(element);
                }
            }
            Expression::BranchAccess(BranchAccess::Nodes {
                pos,
                neg,
                pos_indices,
                neg_indices,
                ..
            }) => {
                self.rename(pos);
                if let Some(neg) = neg {
                    self.rename(neg);
                }
                for index in pos_indices.iter_mut().chain(neg_indices.iter_mut()) {
                    self.substitute(index);
                }
            }
            Expression::BranchAccess(BranchAccess::Branch { name, index, .. }) => {
                self.rename(name);
                if let Some(index) = index {
                    self.substitute(index);
                }
            }
            Expression::Digital(digital) => self.substitute_digital(digital),
            Expression::AnalogOperator(AnalogOperator::Limit {
                proposed,
                candidate,
                type_metadata,
                ..
            }) => {
                self.substitute(proposed);
                self.substitute(candidate);
                if let Some(value) = type_metadata {
                    self.substitute(value);
                }
            }
            Expression::NoiseSource(NoiseSource::White { power, .. }) => self.substitute(power),
            Expression::NoiseSource(NoiseSource::Flicker {
                power, exponent, ..
            }) => {
                self.substitute(power);
                self.substitute(exponent);
            }
            Expression::NoiseSource(NoiseSource::Table { data, .. }) => {
                for value in data {
                    self.substitute(value);
                }
            }
            Expression::Number(_)
            | Expression::StringLit(_)
            | Expression::NullArgument(_)
            | Expression::AnalogOperator(AnalogOperator::LimiterArgument { .. }) => {}
        }
        if !self.packed.is_empty() {
            self.flatten_read(expression);
        }
        if let Some(access) = self.records {
            access.read(expression);
        }
        if let Some(access) = self.aggregates
            && !(self.parameter_actual && matches!(expression, Expression::ArrayLiteral(_)))
        {
            access.read(expression, &self.scoped_names);
        }
    }

    fn substitute_digital(&self, digital: &mut DigitalExpr) {
        match digital {
            DigitalExpr::FourState(_) => {}
            DigitalExpr::ArraySelect(select) => {
                self.rename(&mut select.name);
                for child in select.children_mut() {
                    self.substitute(child);
                }
            }
            DigitalExpr::PartSelect(select) => {
                self.rename(&mut select.name);
                self.substitute(&mut select.msb);
                self.substitute(&mut select.lsb);
            }
            DigitalExpr::IndexedPartSelect(select) => {
                self.rename(&mut select.name);
                for child in select.children_mut() {
                    self.substitute(child);
                }
            }
            DigitalExpr::Xnor(xnor) => {
                self.substitute(&mut xnor.left);
                self.substitute(&mut xnor.right);
            }
            DigitalExpr::Inside(set) => {
                self.substitute(&mut set.value);
                for item in &mut set.items {
                    self.substitute(item);
                }
            }
            DigitalExpr::ValueRange(range) => {
                for bound in range.lower.iter_mut().chain(&mut range.upper) {
                    self.substitute(bound);
                }
            }
            DigitalExpr::CaseEquality(equality) | DigitalExpr::WildcardEquality(equality) => {
                self.substitute(&mut equality.left);
                self.substitute(&mut equality.right);
            }
            DigitalExpr::Reduction(reduction) => self.substitute(&mut reduction.operand),
            DigitalExpr::EnumStep(step) => {
                self.substitute(&mut step.current);
                self.substitute(&mut step.count);
            }
            DigitalExpr::IntegralCast(cast) => {
                if let Some(access) = self.aggregates {
                    access.typed_pattern(cast);
                }
                if let Some(types) = &self.cast_types
                    && packed::has_pattern(&cast.operand)
                    && let Err(error) = self.cast_pattern(cast, types)
                {
                    self.packed_error.borrow_mut().get_or_insert(error);
                }
                if let IntegralCastTarget::Width(width) = &mut cast.target {
                    // A bare cast size can instead name a type in the
                    // declaring package. Retain local name shadowing.
                    if let Some(qualify) = self.package_name
                        && let Expression::Identifier(id) = width.as_mut()
                        && !self.scoped_names.contains_key(&id.name)
                    {
                        qualify(&mut id.name, true);
                    } else {
                        self.substitute(width);
                    }
                }
                self.substitute(&mut cast.operand);
            }
            DigitalExpr::ArithmeticShiftRight(shift) => {
                self.substitute(&mut shift.left);
                self.substitute(&mut shift.right);
            }
        }
    }

    fn substitute_concat_element(&self, element: &mut ArrayLiteralElement) {
        match element {
            ArrayLiteralElement::Value(value) => self.substitute(value),
            ArrayLiteralElement::Replication(replication) => {
                self.substitute(&mut replication.count);
                for inner in &mut replication.elements {
                    self.substitute_concat_element(inner);
                }
            }
        }
    }

    fn substitute_lvalue(&self, target: &mut DigitalLValue) {
        match target {
            DigitalLValue::Identifier { name, .. } => self.rename(name),
            DigitalLValue::ArraySelect(select) => {
                self.rename(&mut select.name);
                for child in select.children_mut() {
                    self.substitute(child);
                }
            }
            DigitalLValue::BitSelect { name, index, .. } => {
                self.rename(name);
                self.substitute(index);
            }
            DigitalLValue::PartSelect { name, msb, lsb, .. } => {
                self.rename(name);
                self.substitute(msb);
                self.substitute(lsb);
            }
            DigitalLValue::IndexedPartSelect(select) => {
                self.rename(&mut select.name);
                for child in select.children_mut() {
                    self.substitute(child);
                }
            }
            DigitalLValue::Concat { elements, .. } => {
                for element in elements {
                    self.substitute_lvalue(element);
                }
            }
        }
        if !self.packed.is_empty() {
            self.flatten_write(target);
        }
        if let Some(access) = self.records {
            access.write(target);
        }
        if let Some(access) = self.aggregates {
            access.write(target);
        }
    }

    fn substitute_statement(&mut self, statement: &mut DigitalStatement, sv: bool) {
        match statement {
            DigitalStatement::Jump(DigitalJump::Return(Some(value)), _) => {
                if let Some(access) = self.records {
                    access.result(value);
                }
                if let Some(name) = self.patterns.as_ref().and_then(|p| p.result.as_ref()) {
                    self.packed_initializer(name, value);
                }
                self.substitute(value);
            }
            DigitalStatement::Jump(..) | DigitalStatement::Null(_) => {}
            DigitalStatement::Block(block) | DigitalStatement::Fork(block) => {
                let shadows = self.substitute_locals(
                    Vec::new(),
                    &mut block.variables,
                    &mut block.digital_variables,
                    sv,
                );
                for inner in &mut block.statements {
                    self.substitute_statement(inner, sv);
                }
                self.restore(shadows);
            }
            DigitalStatement::BlockingAssign(assign)
            | DigitalStatement::NonblockingAssign(assign) => self.substitute_assign(assign),
            DigitalStatement::Conditional(conditional) => {
                self.substitute(&mut conditional.condition);
                self.substitute_statement(&mut conditional.then_branch, sv);
                if let Some(branch) = &mut conditional.else_branch {
                    self.substitute_statement(branch, sv);
                }
            }
            DigitalStatement::Case(case) => {
                self.substitute(&mut case.selector);
                for item in &mut case.items {
                    for label in &mut item.labels {
                        self.substitute(label);
                    }
                    self.substitute_statement(&mut item.statement, sv);
                }
                if let Some(default) = &mut case.default {
                    self.substitute_statement(default, sv);
                }
            }
            DigitalStatement::For(statement) => {
                for assignment in statement.init.iter_mut().chain(&mut *statement.update) {
                    self.substitute_assign(assignment);
                }
                self.substitute(&mut statement.condition);
                self.substitute_statement(&mut statement.body, sv);
            }
            DigitalStatement::While(statement) => {
                self.substitute(&mut statement.condition);
                self.substitute_statement(&mut statement.body, sv);
            }
            DigitalStatement::Repeat(statement) => {
                self.substitute(&mut statement.count);
                self.substitute_statement(&mut statement.body, sv);
            }
            DigitalStatement::Forever(statement) => {
                self.substitute_statement(&mut statement.body, sv);
            }
            DigitalStatement::Timing(timing) => {
                self.substitute_timing(&mut timing.control);
                if let Some(inner) = &mut timing.statement {
                    self.substitute_statement(inner, sv);
                }
            }
            DigitalStatement::SystemTask(task) => {
                for argument in &mut task.args {
                    self.substitute(argument);
                }
            }
            DigitalStatement::TaskEnable(enable) => {
                self.rename(&mut enable.name);
                for argument in &mut enable.args {
                    self.substitute(argument);
                }
                if let Some(calls) = self.calls {
                    calls.bind(self, &enable.name, &mut enable.args, enable.span);
                }
            }
            DigitalStatement::Wait(wait) => {
                self.substitute(&mut wait.condition);
                if let Some(inner) = &mut wait.statement {
                    self.substitute_statement(inner, sv);
                }
            }
            DigitalStatement::EventTrigger(trigger) => self.substitute_lvalue(&mut trigger.target),
            DigitalStatement::ProceduralContinuous(statement) => {
                if let Some(access) = self.records {
                    access.override_target(&statement.target);
                }
                if let Some(access) = self.records
                    && let Some(value) = &mut statement.value
                {
                    access.assignment(&statement.target, value);
                }
                self.substitute_lvalue(&mut statement.target);
                if let Some(value) = &mut statement.value {
                    self.substitute(value);
                }
            }
            DigitalStatement::Disable(_) => {}
        }
    }

    fn substitute_assign(&self, assign: &mut DigitalAssign) {
        if let Some(access) = self.records {
            access.assignment(&assign.target, &mut assign.value);
        }
        if let Some(access) = self.aggregates {
            access.assignment(&assign.target, &mut assign.value);
        }
        if !self.packed.is_empty() {
            self.packed_assignment(&assign.target, &mut assign.value);
        }
        self.substitute_lvalue(&mut assign.target);
        if let Some(timing) = &mut assign.timing {
            self.substitute_timing(timing);
        }
        self.substitute_assignment_value(&assign.target, &mut assign.value);
    }

    fn substitute_assignment_value(&self, target: &DigitalLValue, value: &mut Expression) {
        if let Some(targets) = &self.array_targets
            && let DigitalLValue::Identifier { name, .. } = target
            && targets.contains(name)
        {
            self.substitute_array_operand(value);
        } else {
            self.substitute(value);
        }
    }

    fn substitute_array_operand(&self, value: &mut Expression) {
        if let Expression::Conditional(branch) = value {
            self.substitute(&mut branch.condition);
            self.substitute_array_operand(&mut branch.then_expr);
            self.substitute_array_operand(&mut branch.else_expr);
        } else {
            self.substitute_parameter_value(value);
        }
    }

    fn substitute_timing(&self, control: &mut TimingControl) {
        match control {
            TimingControl::Delay(delay) => self.substitute(&mut delay.value),
            TimingControl::Event(event) => {
                if let Some(count) = &mut event.repeat {
                    self.substitute(count);
                }
                if let Sensitivity::Explicit(terms) = &mut event.sensitivity {
                    for term in terms {
                        self.substitute(&mut term.signal);
                    }
                }
            }
        }
    }
}

/// VAMS-2023 6.6 permits localparams, storage, functions and analog bodies,
/// but excludes ports and ordinary parameter declarations from generated scopes.
fn reject_declarations(items: &Module) -> Result<(), ParseError> {
    let invalid = items
        .port_declarations
        .first()
        .map(|value| ("port declaration", value.span))
        .or_else(|| {
            items
                .parameters
                .first()
                .map(|value| ("parameter declaration (use localparam)", value.span))
        })
        .or_else(|| {
            items
                .aliasparams
                .first()
                .map(|value| ("parameter alias declaration", value.span))
        });
    if let Some((what, span)) = invalid {
        return Err(ParseError::new(
            ParseErrorKind::UnsupportedConstruct {
                context: "generate block".into(),
                found: format!(
                    "{what}; VAMS-2023 6.6 excludes module-interface declarations from a generate block"
                ),
            },
            span,
        ));
    }
    Ok(())
}
