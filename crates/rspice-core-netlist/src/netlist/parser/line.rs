//! Top-level line normalization and dispatch.

use super::scoping::ModelDefinitionDeferrals;
use super::*;

/// Strip inline comments using the selected SPICE dialect's comment rules.
///
/// Ngspice accepts token-leading `$` and `//` as inline comment markers, and
/// reads a line that opens with `#` as a comment. Xyce's field scanner does
/// not: both spellings are legal in a standalone DEV/NODE field, so only
/// semicolon comments are removed in Xyce mode.  The caller supplies the
/// dialect policy explicitly so preprocessing and parsing use the same
/// lexical contract.
pub(super) fn strip_inline_semicolon_comment_with_non_semicolon_comments(
    line: &str,
    allow_non_semicolon_comments: bool,
) -> &str {
    // Every comment marker below is one of these bytes, so a card with none
    // of them has nothing to strip.
    if !line
        .bytes()
        .any(|byte| matches!(byte, b';' | b'$' | b'/' | b'#'))
    {
        return line;
    }

    // ngspice rewrites a leading `#` to `*` (inp_stripcomments_line in
    // inpcom.c), and reads an indented one the same way.
    if allow_non_semicolon_comments && line.trim_start().starts_with('#') {
        return &line[..0];
    }

    // A quote runs to the next of its kind, as the lexer reads it: LTspice
    // ends `file="d\";junk"` at `d\` and drops `;junk"` as a comment, and
    // Xyce's field scanner gives a backslash no meaning. ngspice alone
    // (`inp_stripcomments_line`) keeps a quote open past `\"`.
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut chars = line.char_indices().peekable();
    let mut prev_char: Option<char> = None;

    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\'' if !in_double_quote => {
                in_single_quote = !in_single_quote;
            }
            '"' if !in_single_quote => {
                in_double_quote = !in_double_quote;
            }
            ';' if !in_single_quote && !in_double_quote => {
                return &line[..idx];
            }
            // ngspice starts a comment at a `$` that opens the line or
            // follows a space, comma or tab, whatever comes after it
            // (inp_stripcomments_line in inpcom.c): `1k $load` is a
            // comment. Xyce permits `$` inside a DEV/NODE name (for
            // example `V1$`), so a `$` contiguous with the preceding
            // field still belongs to it. PSpice reserves `$<letter>_`
            // names for global and digital nodes (`$G_DPWR`, `$D_HI`,
            // `$N_0001`); ngspice reads those only in its PSpice mode,
            // and since the digital primitives that use them parse here
            // in the same deck, they remain names.
            '$' if allow_non_semicolon_comments
                && !in_single_quote
                && !in_double_quote
                && prev_char.is_none_or(|prev| prev.is_whitespace() || prev == ',')
                && !is_pspice_reserved_node_name(&line[idx + ch.len_utf8()..]) =>
            {
                return &line[..idx];
            }
            '/' if allow_non_semicolon_comments
                && !in_single_quote
                && !in_double_quote
                && matches!(chars.peek(), Some((_, '/')))
                && prev_char.is_none_or(|prev: char| prev.is_whitespace()) =>
            {
                return &line[..idx];
            }
            _ => {}
        }
        prev_char = Some(ch);
    }
    line
}

/// Whether the text after a `$` spells a PSpice reserved node name: a letter
/// and an underscore, as in `$G_DPWR`, `$D_NC` and Capture's `$N_0001`.
fn is_pspice_reserved_node_name(after_dollar: &str) -> bool {
    let mut chars = after_dollar.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.next() == Some('_')
}

/// How the engine reads a source's comments, and whether its first line is a
/// title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// A SPICE deck run as the root: its first line is the title, which no
    /// card is read from.
    DeckRoot,
    /// SPICE text with no title line: a file a deck's `.include` or `.lib`
    /// reads, or a deck a `simulator lang=` line hands to the Spectre front
    /// end, which reads the Spectre parts of it by Spectre's rules.
    Included,
    /// A `.scs` file: Spectre from its first line, with `//`, `/* */` and
    /// line-opening `*` comments, and no title.
    Spectre,
}

impl SourceKind {
    /// How the engine reads the source at `path` holding `text`, read as the
    /// root deck when `root`.
    #[must_use]
    pub fn of(path: &std::path::Path, text: &str, root: bool) -> Self {
        if crate::netlist::spectre_adapter::is_scs_path(path) {
            Self::Spectre
        } else if root && !crate::netlist::spectre_adapter::is_spectre_source(path, text) {
            Self::DeckRoot
        } else {
            Self::Included
        }
    }
}

/// Where the comment on one line of a source starts, as a byte offset, by the
/// parser's own rules. In SPICE: a line opening with `*` or `#`, and a `;`
/// outside quotes, a `$` after a space, comma or tab that does not open a
/// PSpice `$G_`/`$N_` name, or a `//` after a space. In Spectre: `//` and
/// `/*` outside quotes, and a line opening with `*`.
///
/// The line is read on its own. A root deck's title line, a Spectre block
/// comment opened on an earlier line, and a `simulator lang=` switch are
/// [`comment_ranges`]'s to see.
#[must_use]
pub fn comment_start(line: &str, kind: SourceKind) -> Option<usize> {
    match kind {
        SourceKind::DeckRoot | SourceKind::Included => spice_comment_start(line),
        SourceKind::Spectre => crate::netlist::spectre_adapter::spectre_comment_start(line),
    }
}

/// Every stretch of `text` no card is read from: its comments and a root
/// deck's title line, as byte ranges in order. A range never covers a line
/// break: a block comment over several lines is one range per line.
#[must_use]
pub fn comment_ranges(text: &str, kind: SourceKind) -> Vec<std::ops::Range<usize>> {
    let mut lines = text.split('\n').scan(0, |offset, line| {
        let start = *offset;
        *offset += line.len() + 1;
        Some((start, line.strip_suffix('\r').unwrap_or(line)))
    });
    let mut ranges = Vec::new();
    if kind == SourceKind::DeckRoot
        && let Some((_, title)) = lines.next()
        && !title.is_empty()
    {
        ranges.push(0..title.len());
    }
    crate::netlist::spectre_adapter::source_comment_ranges(
        lines,
        kind == SourceKind::Spectre,
        spice_comment_start,
        &mut ranges,
    );
    ranges
}

/// Where the comment on one line of SPICE starts.
pub(crate) fn spice_comment_start(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start().len();
    if line[indent..].starts_with(['*', '#']) {
        return Some(indent);
    }
    let kept = strip_inline_semicolon_comment_with_non_semicolon_comments(line, true).len();
    (kept < line.len()).then_some(kept)
}

/// Every directive spelling that compiles a Verilog-A source into a deck.
///
/// `.va` and `.veriloga` are RSpice's own; `.hdl`, `.vams`, `.verilog` and
/// `.ahdl_include` (the SPICE-deck spelling of Spectre's `ahdl_include`) are
/// what decks written for other tools call the same card. All six take the
/// same fields, produce the same directive and resolve through the same chain,
/// so a deck can be read without being rewritten. The set is closed: a near
/// miss like `.vams2` stays an unknown card rather than silently importing a
/// model.
const VERILOGA_SOURCE_COMMANDS: [&str; 6] = [
    ".va",
    ".veriloga",
    ".hdl",
    ".vams",
    ".verilog",
    ".ahdl_include",
];

/// Whether a directive head names a Verilog-A source, in any letter case.
pub(super) fn is_veriloga_source_command(command: &str) -> bool {
    VERILOGA_SOURCE_COMMANDS
        .iter()
        .any(|spelling| command.eq_ignore_ascii_case(spelling))
}

pub(super) fn parse_veriloga_directive(line: &str) -> Option<VerilogAInclude> {
    let mut parts = line.trim().splitn(2, char::is_whitespace);
    let command = parts.next()?;
    if !is_veriloga_source_command(command) {
        return None;
    }

    let remainder = parts.next()?.trim();
    if remainder.is_empty() {
        return None;
    }

    let (raw_path, rest) = consume_quoted_or_token(remainder)?;
    let path = raw_path.trim();
    if path.is_empty() {
        return None;
    }

    let mut model_name = None;
    let mut selected_module = None;
    let mut discipline_resolution = None;
    const RESOLUTION: &str = "discipline_resolution=";
    let mut defines = Vec::new();
    let mut undefines = Vec::new();
    let mut include_paths = Vec::new();
    let mut rest = rest.trim();
    while !rest.is_empty() {
        if rest
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("define="))
        {
            let (definition, suffix) = consume_quoted_or_token(&rest[7..])?;
            defines.push(parse_source_define(&definition)?);
            rest = suffix.trim();
        } else if rest
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("undef="))
        {
            let (name, suffix) = consume_quoted_or_token(&rest[6..])?;
            let (name, None) = parse_source_define(&name)? else {
                return None;
            };
            undefines.push(name);
            rest = suffix.trim();
        } else if rest
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("incdir="))
        {
            let (directory, suffix) = consume_quoted_or_token(&rest[7..])?;
            if directory.is_empty() {
                return None;
            }
            include_paths.push(std::path::PathBuf::from(directory));
            rest = suffix.trim();
        } else if rest
            .get(..RESOLUTION.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(RESOLUTION))
        {
            if discipline_resolution.is_some() {
                return None;
            }
            let (mode, suffix) = consume_quoted_or_token(&rest[RESOLUTION.len()..])?;
            discipline_resolution = Some(mode.parse().ok()?);
            rest = suffix.trim();
        } else if rest
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("module="))
        {
            if selected_module.is_some() {
                return None;
            }
            let (module, suffix) = consume_quoted_or_token(&rest[7..])?;
            if module.is_empty() {
                return None;
            }
            selected_module = Some(module);
            rest = suffix.trim();
        } else {
            if model_name.is_some()
                || selected_module.is_some()
                || discipline_resolution.is_some()
                || !defines.is_empty()
                || !undefines.is_empty()
                || !include_paths.is_empty()
            {
                return None;
            }
            let (alias, suffix) = consume_quoted_or_token(rest)?;
            if alias.is_empty() || alias.contains('=') {
                return None;
            }
            model_name = Some(alias);
            rest = suffix.trim();
        }
    }

    Some(VerilogAInclude {
        file_path: std::path::PathBuf::from(path),
        model_name,
        selected_module,
        discipline_resolution,
        defines,
        undefines,
        include_paths,
        // The tokenizer sees one line with no file or position around it. A
        // netlist parse replaces this with the physical location that wrote
        // the directive, which is the directory a relative path resolves
        // against.
        origin: NetlistSourceLocation::in_memory(0),
        generated_source: None,
    })
}

/// One `define=NAME[=VALUE]` of a Verilog-A source line, as the source's
/// preprocessor takes it: `NAME` a macro identifier (a letter or `_`, then
/// letters, digits, `_` or `$`), the empty macro when no value is written.
fn parse_source_define(definition: &str) -> Option<(String, Option<String>)> {
    let (name, value) = match definition.split_once('=') {
        Some((name, value)) => (name, Some(value.to_owned())),
        None => (definition, None),
    };
    let mut characters = name.chars();
    let identifier = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '$'
        });
    identifier.then(|| (name.to_owned(), value))
}

/// One field of a Verilog source line: a quoted one up to its closing quote,
/// as written, so `"C:\hdl\top.v"` keeps the separators the deck lexer
/// keeps, or one run of non-blank characters.
pub(super) fn consume_quoted_or_token(input: &str) -> Option<(String, &str)> {
    let trimmed = input.trim_start();
    let first = trimmed.chars().next()?;

    if first == '"' || first == '\'' {
        let body = &trimmed[1..];
        let end = body.find(first)?;
        let rest = &body[end + 1..];
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        return Some((body[..end].to_owned(), rest.trim_start()));
    }

    let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let token = trimmed[..end].to_string();
    let rest = trimmed[end..].trim_start();
    Some((token, rest))
}

fn expect_xspice_instance_name(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<String, ParseError> {
    expect_element_name(stream, line_num)
}

#[cfg(test)]
pub(super) fn process_line(
    line: &str,
    line_num: usize,
    origin: &NetlistSourceLocation,
    state: &mut ParseState,
) -> Result<(), ParseError> {
    finish_non_aborting_parse(process_line_with_abort(
        line, line_num, origin, state, &NoAbort,
    ))
}

pub(super) fn process_line_with_abort(
    line: &str,
    line_num: usize,
    origin: &NetlistSourceLocation,
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    if super::machine::process_machine_line(line, line_num, origin, state)? {
        return Ok(());
    }
    // An HSPICE N-port line `S1 n1 n2 0 model m=2` has a switch card's shape
    // with parameters after its model, so it is told apart by its card.
    if let Some((model_card, switch_card)) = super::tlines::inline_switch_model(line)
        && !state.urc_lines.names_nport_model(line, &state.models)
    {
        process_line_with_abort(&model_card, line_num, origin, state, abort)?;
        return process_line_with_abort(&switch_card, line_num, origin, state, abort);
    }
    let temperature_depth = state.open_subcircuits().count();
    let authored_element_name = line
        .split_whitespace()
        .next()
        .map(|name| name.trim_end_matches(','))
        .filter(|name| !name.starts_with('.'));

    // HSPICE table-driven sweeps resolve through multi-run expansion
    // (`netlist::multi_run`); in a direct parse the analysis is skipped
    // with a warning instead of failing, so unexpanded decks still load.
    if crate::netlist::multi_run::references_data_table(line) {
        log::warn!(
            "line {line_num}: analysis references a .DATA table; table-driven sweeps \
             run via multi-run expansion - analysis skipped in this parse"
        );
        return Ok(());
    }

    let head = line.split_whitespace().next().unwrap_or("");

    // Check for .SUBCKT start
    if head.eq_ignore_ascii_case(".subckt") {
        let (mut subckt, provisional_error) =
            parse_subckt_def(line, line_num, state.condition_scope(), abort)?;
        subckt.body.reading = Some(crate::netlist::subcircuit_body::ExpressionReading::capture(
            state.condition_scope(),
        ));
        if let Some(error) = provisional_error
            && let Err(error) = state.leave_to_instances(error, line_num, origin, true)
        {
            state
                .temperature_options
                .retain_card_error(error, line_num, origin);
        }
        let parent_scope = state
            .subckt_stack
            .last()
            .map(|frame| frame.qualified_name.as_str());
        let qualified_name = qualify_nested_subckt_name(parent_scope, &subckt.name);
        let mut local_params = state
            .subckt_stack
            .last()
            .map(|frame| frame.local_params.clone())
            .unwrap_or_else(|| state.params.clone());
        local_params.begin_child_definition_scope();
        for (name, value) in &subckt.params {
            local_params.set(name, *value);
        }
        for (name, expression) in &subckt.expr_params {
            if !subckt
                .params
                .iter()
                .any(|(numeric, _)| numeric.eq_ignore_ascii_case(name))
            {
                local_params.define_parameter_expression(name, expression, None);
                local_params.retain_expression_origin(name, false, origin);
            }
        }
        for (name, value) in &subckt.string_params {
            local_params.set_string(name, value.clone());
        }
        let mut formal_names = HashSet::new();
        for name in subckt
            .params
            .iter()
            .map(|(name, _)| name)
            .chain(subckt.expr_params.iter().map(|(name, _)| name))
            .chain(subckt.string_params.iter().map(|(name, _)| name))
        {
            if formal_names.insert(name.to_ascii_uppercase()) {
                let acceptance = local_params.accepts_parameter_definition(name, false, origin);
                debug_assert!(acceptance.authoritative);
            }
        }
        state.scopes.open();
        state.subckt_stack.push(SubcktFrame {
            role: state::FrameRole::Subcircuit,
            text: Default::default(),
            def: subckt,
            qualified_name,
            opened_at: origin.clone(),
            local_params,
            element_names: ElementNameRegistry::default(),
            varying: Default::default(),
        });
        state.note_varying_defaults(abort)?;
        return Ok(());
    }

    // Check for .ENDS
    if head.eq_ignore_ascii_case(".ends") {
        let mut fields = line.split_whitespace();
        fields.next();
        let end_name = fields.collect::<Vec<_>>();

        let Some(open_frame) = state.subckt_stack.last() else {
            if !state.allow_unmatched_subckt_ends {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: ".ENDS without matching .SUBCKT".to_string(),
                }
                .into());
            }
            // Xyce treats an unmatched .ENDS as a warning and ignores the
            // card.  Keep parsing the surrounding top-level circuit so
            // legacy decks that contain redundant terminators retain their
            // canonical Xyce behavior.
            log::warn!("line {line_num}: Subcircuit .ENDS without .SUBCKT, ignoring");
            return Ok(());
        };
        if open_frame.role != state::FrameRole::Subcircuit {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    ".ENDS of subcircuit '{}' stands inside the .if branch opened at {}, before \
                     its .endif",
                    open_frame.def.name, open_frame.opened_at
                ),
            }
            .into());
        }

        if state.enforce_subckt_end_names && !end_name.is_empty() {
            let end_name = end_name.join("");
            if !end_name.eq_ignore_ascii_case(&open_frame.def.name)
                && !end_name.eq_ignore_ascii_case(&open_frame.qualified_name)
            {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        ".ENDS '{end_name}' does not match open .SUBCKT '{}'",
                        open_frame.def.name
                    ),
                }
                .into());
            }
        }

        let mut frame = state
            .subckt_stack
            .pop()
            .expect("open .SUBCKT frame checked before pop");
        state.bind_local_names(&frame.qualified_name, &mut frame.def);

        let original_name = std::mem::replace(&mut frame.def.name, frame.qualified_name);
        let finalized = frame.def;
        state.scopes.close(frame.local_params);

        if let Some(parent) = state.subckt_stack.last_mut() {
            let declared = &mut parent.def.body.open().declared;
            declared.declare_subcircuit(&original_name, &finalized.name);
            parent.def.nested_subcircuits.push(finalized.clone());
        } else {
            state.warn_of_another_definition(&finalized.name, frame.opened_at, frame.text);
        }

        state.subcircuits.push(finalized);
        return Ok(());
    }

    // If inside subcircuit, add elements to subcircuit
    if state.subckt_stack.last().is_some() {
        if line
            .as_bytes()
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b".MODEL"))
        {
            let enclosing_scopes: Vec<String> = state
                .subckt_stack
                .iter()
                .rev()
                .map(|frame| frame.qualified_name.clone())
                .collect();
            let models = &mut state.models;
            let model_bare_ident_deferrals = &mut state.model_bare_ident_deferrals;
            let pending_xyce_diode_model_warnings = &mut state.pending_xyce_diode_model_warnings;
            let pending_ako_models = &mut state.pending_ako_models;
            let frame = state
                .subckt_stack
                .last_mut()
                .expect("subcircuit presence already checked");
            let tokens = tokenize(line).map_err(|e| lex_to_parse_error(e, line_num))?;
            let mut stream = TokenStream::new(tokens);
            stream.advance(); // skip .MODEL
            let mut model = parse_model_definition(
                &mut stream,
                line_num,
                origin,
                &frame.local_params,
                models,
                true,
                ModelDefinitionDeferrals {
                    bare_ident_deferrals: model_bare_ident_deferrals,
                    pending_xyce_diode_model_warnings,
                    pending_ako_models,
                    enclosing_scopes: &enclosing_scopes,
                },
            )?;
            crate::netlist::resolve_model_files_beside_owner(&mut model, origin.path.as_deref());
            model.name =
                frame
                    .def
                    .body
                    .declare_model(&frame.qualified_name, &model.name, &model.model_type);
            for tolerance in &mut model.tolerances {
                tolerance.card.clone_from(&model.name);
            }
            state.expression_origins.note_model(&model, origin);
            models.push(model);
            return Ok(());
        }

        // Its branches are part of the subcircuit wherever a name is shown
        // or a card looks for another by name.
        let subcircuit = state
            .open_subcircuit()
            .map(|frame| frame.qualified_name.clone())
            .unwrap_or_default();
        {
            let analyses = &mut state.analyses;
            let lin_analysis = &mut state.lin_analysis;
            let fft_analyses = &mut state.fft_analyses;
            let unknown_warned = &mut state.unknown_warned;
            let models = &mut state.models;
            let device_initial_conditions = &mut state.device_initial_conditions;
            let global_nodes = &mut state.global_nodes;
            let saves = &mut state.saves;
            let output_requests = &mut state.output_requests;
            let startup_directives = &mut state.startup_directives;
            let options = &mut state.options;
            let diagnostics = &mut state.diagnostics;
            let spef_includes = &mut state.spef_includes;
            let model_bare_ident_deferrals = &mut state.model_bare_ident_deferrals;
            let pending_xyce_diode_model_warnings = &mut state.pending_xyce_diode_model_warnings;
            let pending_ako_models = &mut state.pending_ako_models;
            let bias_files = &mut state.bias_files;
            let (frame, around) = state
                .subckt_stack
                .split_last_mut()
                .expect("subcircuit presence already checked");
            let mut subckt_elements = Vec::new();
            let mut subckt_initial_conditions = Vec::new();
            let mut subckt_node_sets = Vec::new();
            // Subcircuits don't get standalone measurements parsing
            let mut dummy_measurements = Vec::new();
            parse_line(
                line,
                line_num,
                &mut subckt_elements,
                true,
                &mut frame.local_params,
                &mut dummy_measurements,
                ParseLineContext {
                    abort,
                    analysis_cards: &mut state.analysis_cards,
                    startup_cards: &mut state.startup_cards,
                    scopes: &mut state.scopes,
                    parameter_direction: state.parameter_direction.as_deref_mut(),
                    parameter_overrides: &[],
                    root_redefinitions: None,
                    analyses,
                    monte_carlo_source_cards: &mut state.monte_carlo_source_cards,
                    lin_analysis,
                    fft_analyses,
                    unknown_warned,
                    models,
                    model_bare_ident_deferrals,
                    pending_xyce_diode_model_warnings,
                    pending_ako_models,
                    initial_conditions: &mut subckt_initial_conditions,
                    device_initial_conditions,
                    node_sets: &mut subckt_node_sets,
                    startup_directives,
                    startup_scope: StartupDirectiveScope::Subcircuit {
                        qualified_definition: frame.qualified_name.clone(),
                        qualified_instances: Vec::new(),
                    },
                    global_nodes,
                    assertions: None,
                    vector_files: None,
                    bias_files: Some(bias_files),
                    wave_files: None,
                    saves,
                    output_requests,
                    options,
                    temperature_options: temperature::TemperatureOptionSink {
                        plan: &mut state.temperature_options,
                        depth: temperature_depth,
                        origin,
                    },
                    diagnostics,
                    pspice_chebyshev_source_count: &mut state.pspice_chebyshev_source_count,
                    spef_includes,
                    origin,
                    spice_dialect: state.spice_dialect,
                    root_dialect: state.root_reading.source_rules.dialect,
                    deferred_body_params: Some(&mut frame.def.body.open().expr_params),
                    urc_lines: &mut state.urc_lines,
                },
            )?;
            let scope = format!("SUBCIRCUIT:{}", subcircuit.to_ascii_uppercase());
            frame.element_names.register_inside(
                frame.role.bodies_around(around),
                &subckt_elements,
                authored_element_name,
                &scope,
                line_num,
            )?;
            for element in &mut subckt_elements {
                state
                    .root_reading
                    .bind_behavioral(&mut element.kind, &frame.local_params);
                crate::netlist::source_defaults::bind_local_defaults(
                    &mut element.kind,
                    frame.local_params.source_rules,
                    state.root_reading.source_rules,
                    &element.name,
                    line_num,
                )?;
                crate::netlist::resolve_element_files_beside_owner(element, origin.path.as_deref());
            }
            for element in &subckt_elements {
                let key =
                    crate::netlist::element_origin_key(Some(&frame.qualified_name), &element.name);
                state.deferred_readings.record(
                    &key,
                    element,
                    &frame.local_params,
                    frame.def.body.reading.unwrap_or(state.root_reading),
                );
                state.element_origins.insert(key, origin.clone());
            }
            MutualInductorSemanticRecord::append_parsed_elements(
                &mut state.mutual_inductor_records,
                &subckt_elements,
                Some(&subcircuit),
                origin,
                line,
            );
            let defined = capture_subckt_body_scope(line, &mut frame.def, &frame.local_params);
            let cards = frame.def.body.open();
            cards.elements.extend(subckt_elements);
            cards.initial_conditions.extend(subckt_initial_conditions);
            cards.node_sets.extend(subckt_node_sets);
            for name in &defined {
                if cards
                    .expr_params
                    .iter()
                    .any(|(expression, _)| expression.eq_ignore_ascii_case(name))
                {
                    let subcircuit = &frame.qualified_name;
                    state
                        .expression_origins
                        .note_parameter(subcircuit, name, origin);
                }
            }
            state.note_varying_parameters(&defined, abort)?;
        }
        return Ok(());
    }

    // Normal element/command parsing
    let first_new_element = state.elements.len();
    let first_new_model = state.models.len();
    parse_line(
        line,
        line_num,
        &mut state.elements,
        false,
        &mut state.params,
        &mut state.measurements,
        ParseLineContext {
            abort,
            analysis_cards: &mut state.analysis_cards,
            startup_cards: &mut state.startup_cards,
            scopes: &mut state.scopes,
            parameter_direction: state.parameter_direction.as_deref_mut(),
            parameter_overrides: &state.parameter_overrides,
            root_redefinitions: Some(&mut state.root_redefinitions),
            analyses: &mut state.analyses,
            monte_carlo_source_cards: &mut state.monte_carlo_source_cards,
            lin_analysis: &mut state.lin_analysis,
            fft_analyses: &mut state.fft_analyses,
            unknown_warned: &mut state.unknown_warned,
            models: &mut state.models,
            model_bare_ident_deferrals: &mut state.model_bare_ident_deferrals,
            pending_xyce_diode_model_warnings: &mut state.pending_xyce_diode_model_warnings,
            pending_ako_models: &mut state.pending_ako_models,
            initial_conditions: &mut state.initial_conditions,
            device_initial_conditions: &mut state.device_initial_conditions,
            node_sets: &mut state.node_sets,
            startup_directives: &mut state.startup_directives,
            startup_scope: StartupDirectiveScope::TopLevel,
            global_nodes: &mut state.global_nodes,
            assertions: Some(&mut state.assertions),
            vector_files: Some(&mut state.vector_files),
            bias_files: Some(&mut state.bias_files),
            wave_files: Some(&mut state.wave_files),
            saves: &mut state.saves,
            output_requests: &mut state.output_requests,
            options: &mut state.options,
            temperature_options: temperature::TemperatureOptionSink {
                plan: &mut state.temperature_options,
                depth: 0,
                origin,
            },
            diagnostics: &mut state.diagnostics,
            pspice_chebyshev_source_count: &mut state.pspice_chebyshev_source_count,
            spef_includes: &mut state.spef_includes,
            origin,
            spice_dialect: state.spice_dialect,
            root_dialect: state.root_reading.source_rules.dialect,
            deferred_body_params: None,
            urc_lines: &mut state.urc_lines,
        },
    )?;
    state.element_names.register(
        &state.elements[first_new_element..],
        authored_element_name,
        "TOP_LEVEL",
        line_num,
    )?;
    for model in state.models.iter().skip(first_new_model) {
        state.expression_origins.note_model(model, origin);
    }
    for element in &mut state.elements[first_new_element..] {
        state
            .root_reading
            .bind_behavioral(&mut element.kind, &state.params);
        crate::netlist::source_defaults::bind_local_defaults(
            &mut element.kind,
            state.params.source_rules,
            state.root_reading.source_rules,
            &element.name,
            line_num,
        )?;
        crate::netlist::resolve_element_files_beside_owner(element, origin.path.as_deref());
    }
    for element in &state.elements[first_new_element..] {
        let key = crate::netlist::element_origin_key(None, &element.name);
        state
            .deferred_readings
            .record(&key, element, &state.params, state.root_reading);
        state.element_origins.insert(key, origin.clone());
        if matches!(
            element.kind,
            ElementKind::VoltageSourceDeferred(_)
                | ElementKind::CurrentSourceDeferred(_)
                | ElementKind::DeferredTransfer { .. }
                | ElementKind::Coupling {
                    coefficient_expr: Some(_),
                    ..
                }
        ) || matches!(
            &element.kind,
            ElementKind::TransmissionLine { deferred_params, .. } if !deferred_params.is_empty()
        ) {
            state
                .deferred_source_origins
                .insert(element.name.clone(), origin.clone());
        }
    }
    MutualInductorSemanticRecord::append_parsed_elements(
        &mut state.mutual_inductor_records,
        &state.elements[first_new_element..],
        None,
        origin,
        line,
    );
    Ok(())
}

pub(super) fn parse_line(
    line: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    defer_simple_param_refs: bool,
    params: &mut ParamContext,
    measurements: &mut Vec<MeasureStatement>,
    context: ParseLineContext<'_>,
) -> Result<(), ParseWithAbortError> {
    if context.parameter_direction.is_none()
        && let Some(element) = parse_literal_resistor(line, params, line_num, context.diagnostics)
            .or_else(|| parse_literal_diode(line))
    {
        elements.push(element);
        return Ok(());
    }
    let cancellation = NumericParseAbort::new(context.abort);
    let abort: &dyn AbortSignal = &cancellation;
    let defer_simple_param_refs =
        defer_simple_param_refs || params.expression_references_spectre_statistics(line);
    let ParseLineContext {
        abort: _,
        analysis_cards,
        startup_cards,
        scopes,
        parameter_direction,
        parameter_overrides,
        root_redefinitions,
        analyses,
        monte_carlo_source_cards,
        lin_analysis,
        fft_analyses,
        unknown_warned,
        models,
        initial_conditions,
        device_initial_conditions,
        node_sets,
        startup_directives,
        startup_scope,
        global_nodes,
        assertions,
        vector_files,
        bias_files,
        wave_files,
        saves,
        output_requests,
        options,
        temperature_options,
        diagnostics,
        pspice_chebyshev_source_count,
        spef_includes,
        origin,
        spice_dialect,
        root_dialect,
        deferred_body_params,
        model_bare_ident_deferrals,
        pending_xyce_diode_model_warnings,
        pending_ako_models,
        urc_lines,
    } = context;

    // Tokenize the line
    let tokens = tokenize(line).map_err(|e| lex_to_parse_error(e, line_num))?;
    let mut stream = TokenStream::new(tokens).with_abort(abort);

    // Skip leading whitespace/newlines
    stream.skip_newlines();

    if stream.is_eof() {
        return Ok(());
    }

    let first = match &stream.peek().kind {
        TokenKind::Ident(s) => s.clone(),
        _ => {
            return Err(ParseError::Syntax {
                line: line_num,
                message: "Expected identifier at start of line".to_string(),
            }
            .into());
        }
    };

    let first_char = first.chars().next().unwrap_or(' ');
    // Scoped devices capture their values only when instantiated. Commands
    // still need the selected sink because options mutate the global deck.
    let parameter_direction =
        parameter_direction.filter(|_| !defer_simple_param_refs || first_char == '.');
    // An element's own statistical value is drawn for that element alone.
    // A subcircuit body is drawn again for each instance as the flattener
    // expands it, so what a body line draws as it is read belongs to no
    // instance: its label is never committed, which leaves those draws out.
    let in_body = deferred_body_params.is_some();
    let label = (first_char != '.' || in_body)
        .then(|| {
            rspice_core_base::statistical_draws::label(
                rspice_core_base::statistical_draws::DrawOwner::Instance(first.clone()),
                "value",
                rspice_core_base::statistical_draws::DrawKind::Mismatch,
            )
        })
        .flatten();

    let parsed = match first_char {
        '.' => {
            let parsed = parse_command(
                &mut stream,
                line_num,
                ParseCommandContext {
                    analysis_cards,
                    startup_cards,
                    scopes,
                    parameter_direction,
                    parameter_overrides,
                    root_redefinitions,
                    logical_line: line,
                    analyses,
                    monte_carlo_source_cards,
                    lin_analysis,
                    fft_analyses,
                    unknown_warned,
                    models,
                    model_bare_ident_deferrals,
                    pending_xyce_diode_model_warnings,
                    pending_ako_models,
                    params,
                    initial_conditions,
                    device_initial_conditions,
                    node_sets,
                    startup_directives,
                    startup_scope,
                    global_nodes,
                    measurements,
                    assertions,
                    vector_files,
                    bias_files,
                    wave_files,
                    saves,
                    output_requests,
                    options,
                    temperature_options,
                    diagnostics,
                    spef_includes,
                    origin,
                    spice_dialect,
                    root_dialect,
                    defer_scoped_values: defer_simple_param_refs,
                    deferred_body_params,
                },
                abort,
            );
            if parsed.is_ok() {
                stream.emit_literal_notes(diagnostics);
            }
            return cancellation.finish(parsed);
        }
        'R' => parse_resistor(
            &mut stream,
            line_num,
            elements,
            params,
            diagnostics,
            defer_simple_param_refs,
            parameter_direction,
        ),
        'C' => parse_capacitor(
            &mut stream,
            line_num,
            elements,
            params,
            diagnostics,
            defer_simple_param_refs,
            parameter_direction,
        ),
        'L' => parse_inductor(
            &mut stream,
            line_num,
            elements,
            params,
            diagnostics,
            defer_simple_param_refs,
            parameter_direction,
        ),
        'V' => parse_voltage_source(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
            parameter_direction,
        ),
        'I' => parse_current_source(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
            parameter_direction,
        ),
        'D' => parse_diode(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        'Q' => parse_bjt(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        'M' => parse_mosfet(
            &mut stream,
            line_num,
            elements,
            params,
            diagnostics,
            defer_simple_param_refs,
        ),
        'J' => parse_jfet(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        'X' => parse_subcircuit_instance(line, line_num, elements, params),
        // A PSpice interface device names the digital net it joins; without
        // `DGTLNET`, `N` and `O` are a Verilog-A instance and a transmission
        // line.
        'N' | 'O'
            if params.expression_dialect() != crate::config::ExpressionDialect::Xyce
                && is_pspice_interface_device(line) =>
        {
            parse_pspice_interface_device(line, line_num, elements)
        }
        // `N` is the letter ngspice gives a Verilog-A (OSDI) instance. Xyce
        // has no such element, and a line it starts there is refused.
        'N' if params.expression_dialect() != crate::config::ExpressionDialect::Xyce => {
            parse_subcircuit_instance(line, line_num, elements, params)
        }
        'E' => parse_vcvs(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
            parameter_direction,
        )
        .map(|kind| {
            if kind == VoltageControlledSourceParseKind::PspiceChebyshev {
                *pspice_chebyshev_source_count += 1;
            }
        }),
        'F' => parse_cccs(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
            parameter_direction,
        ),
        'G' => parse_vccs(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
            parameter_direction,
        )
        .map(|kind| {
            if kind == VoltageControlledSourceParseKind::PspiceChebyshev {
                *pspice_chebyshev_source_count += 1;
            }
        }),
        'H' => parse_ccvs(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
            parameter_direction,
        ),
        'B' => parse_behavioral(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        // Coupling and switches
        'K' => parse_coupling(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        // HSPICE's N-port when its model card has type S, otherwise a
        // voltage-controlled switch.
        'S' if urc_lines.names_nport_model(line, models) => {
            nport::parse_s_line(line, &mut stream, line_num, elements)
        }
        'S' => parse_vswitch(&mut stream, line_num, elements),
        'W' => parse_iswitch(&mut stream, line_num, elements),
        // Transmission lines
        'T' => parse_transmission_line(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        'O' => parse_lossless_tline(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        'Y' => parse_lossy_tline(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        'P' => parse_coupled_tlines(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        // MESFET (Z element) - treat like JFET with model
        'Z' => parse_mesfet(
            &mut stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        ),
        // LTspice special function, otherwise an XSPICE code model instance
        'A' => match special_function::special_function_of_line(line, models) {
            Some(function) => special_function::parse_special_function(
                &mut stream,
                line_num,
                function,
                elements,
                params,
                defer_simple_param_refs,
            ),
            None => {
                let name = expect_xspice_instance_name(&mut stream, line_num)?;
                xspice_parser::parse_xspice(
                    &mut stream,
                    line_num,
                    name,
                    elements,
                    params,
                    defer_simple_param_refs,
                    abort,
                )
            }
        },
        // ngspice's distributed RC line when its model card is a URC card,
        // otherwise a PSpice digital primitive.
        'U' if urc_lines.names_urc_model(line, models) => {
            let scope = match &startup_scope {
                StartupDirectiveScope::Subcircuit {
                    qualified_definition,
                    ..
                } => Some(qualified_definition.as_str()),
                StartupDirectiveScope::TopLevel => None,
            };
            urc::read_line(&mut stream, line_num, scope, elements, urc_lines, params)
        }
        'U' => {
            let first = elements.len();
            let parsed =
                parse_pspice_u_device(line, line_num, elements, params, defer_simple_param_refs);
            // A generated module's reports point at the line that wrote it.
            for element in &mut elements[first..] {
                if let crate::netlist::ElementProvenance::GeneratedPspiceHdl(device) =
                    &mut element.provenance
                {
                    device.card = origin.clone();
                }
            }
            if parsed.is_ok() && pspice_u_asks_worst_case(&elements[first..]) {
                let name = line.split_whitespace().next().unwrap_or_default();
                diagnostics.push(ParseDiagnostic::warning_at(
                    origin.clone(),
                    PSPICE_WORST_CASE_TIMING_CODE,
                    format!(
                        "{} asks for PSpice's worst-case digital timing (MNTYMXDLY=4), which \
                         RSpice does not simulate, so it runs at typical timing",
                        name.to_ascii_uppercase()
                    ),
                ));
            }
            parsed
        }
        _ => Err(ParseError::Syntax {
            line: line_num,
            message: format!("Unknown element type: {}", first_char),
        }),
    };
    if parsed.is_ok()
        && !in_body
        && let Some(label) = label
    {
        label.commit();
    }
    if parsed.is_ok() {
        stream.emit_literal_notes(diagnostics);
    }
    cancellation.finish(parsed)
}

/// Keep what a parameter or function card of a subcircuit's body defines for
/// its instances to evaluate, and return the names of its parameters.
fn capture_subckt_body_scope(
    line: &str,
    def: &mut SubcircuitDef,
    params: &ParamContext,
) -> Vec<String> {
    // Only a parameter card, whose first field is a dot command, is read.
    if !line.trim_start_matches([',', ' ', '\t']).starts_with('.') {
        return Vec::new();
    }
    let fields = split_spice_fields(line);
    let Some(command) = fields.first() else {
        return Vec::new();
    };

    if command.eq_ignore_ascii_case(".PARAM")
        || command.eq_ignore_ascii_case(".PARAMS")
        || command.eq_ignore_ascii_case(".PARAMETERS")
        || command.eq_ignore_ascii_case(".CSPARAM")
        || command.eq_ignore_ascii_case(".GLOBAL_PARAM")
    {
        let names = subckt_body_param_names(&fields);
        for name in &names {
            if params.parameter_redefinition_policy() == ParameterRedefinitionPolicy::UseFirst
                && subckt_formal_param_contains(def, name)
            {
                continue;
            }
            let cards = def.body.open();
            if cards
                .expr_params
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
            {
                cards
                    .params
                    .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
                cards
                    .string_params
                    .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            } else if let Some(value) = params.get(name) {
                upsert_case_insensitive(&mut cards.params, name.clone(), value);
                cards
                    .string_params
                    .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            } else if let Some(value) = params.get_string(name) {
                upsert_case_insensitive(&mut cards.string_params, name.clone(), value.to_string());
                cards
                    .params
                    .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            }
        }
        return names;
    }

    if command.eq_ignore_ascii_case(".FUNC")
        && let Some(name) = fields.get(1).map(|field| function_name_from_field(field))
        && let Some(function) = params.get_function(name).cloned()
    {
        let functions = &mut def.body.open().functions;
        functions.retain(|existing| !existing.name.eq_ignore_ascii_case(name));
        functions.push(function);
    }
    Vec::new()
}

pub(super) fn subckt_formal_param_contains(def: &SubcircuitDef, name: &str) -> bool {
    def.params
        .iter()
        .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
        || def
            .expr_params
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
        || def
            .string_params
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
}

fn function_name_from_field(field: &str) -> &str {
    field.split_once('(').map_or(field, |(name, _)| name)
}

fn subckt_body_param_names(fields: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    let mut idx = 1usize;
    while idx < fields.len() {
        let field = &fields[idx];
        if field.eq_ignore_ascii_case("PARAMS") || field.eq_ignore_ascii_case("PARAMS:") {
            idx += 1;
            continue;
        }

        if let Some((name, _)) = field.split_once('=') {
            if !name.is_empty() {
                names.push(name.to_string());
            }
            idx += 1;
            continue;
        }

        if matches!(fields.get(idx + 1).map(String::as_str), Some("=")) {
            names.push(field.clone());
            idx += 3;
            continue;
        }

        // `name =value` is the fourth ordinary assignment spacing. The
        // token parser already accepts it, but this raw-field pass also has
        // to retain the definition in a subcircuit's instance-time scope.
        // Otherwise the local parser can evaluate the declaration while the
        // stored SubcircuitDef silently drops it and flattening later reports
        // an undefined parameter.
        if fields
            .get(idx + 1)
            .is_some_and(|next| next.starts_with('=') && next.len() > 1)
        {
            names.push(field.clone());
            idx += 2;
            continue;
        }

        // `name value`, with no '=', as LTspice, QSPICE and PSpice read it and
        // the token parser takes it: TI's power MOSFET files write
        // `.PARAM pwidthP 5.878`.
        if is_param_name(field) && fields.get(idx + 1).is_some_and(|next| !next.contains('=')) {
            names.push(field.clone());
            idx += 2;
            continue;
        }

        idx += 1;
    }
    names
}

/// Whether `field` can name a parameter: a letter or `_`, then letters,
/// digits and `_`.
fn is_param_name(field: &str) -> bool {
    let mut characters = field.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|rest| rest.is_ascii_alphanumeric() || rest == '_')
}

fn upsert_case_insensitive<T>(items: &mut Vec<(String, T)>, name: String, value: T) {
    if let Some((_, existing_value)) = items
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
    {
        *existing_value = value;
    } else {
        items.push((name, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn veriloga_module_selection_preserves_aliases_and_rejects_malformed_options() {
        for (line, alias, module) in [
            (
                r#".va "models/two devices.va" Alias module=Device"#,
                Some("Alias"),
                Some("Device"),
            ),
            (
                r#".VERILOGA model.va MODULE="Device"; comment"#,
                None,
                Some("Device"),
            ),
            (".va model.va Alias // comment", Some("Alias"), None),
            (".va model.va", None, None),
        ] {
            let include = crate::netlist::parse_veriloga_source_directive(line).unwrap();
            assert_eq!(include.model_name.as_deref(), alias, "{line}");
            assert_eq!(include.selected_module.as_deref(), module, "{line}");
        }
        for line in [
            ".va model.va module=",
            ".va model.va module=\"\"",
            ".va model.va module=\"unterminated",
            ".va \"unterminated",
            ".va model.va alias extra",
            ".va model.va alias unknown=Device",
            ".va model.va module=first module=second",
            ".va model.va module=Device alias",
            ".va \"model.va\"alias",
            ".va model.va module=\"Device\"extra",
        ] {
            assert!(
                crate::netlist::parse_veriloga_source_directive(line).is_none(),
                "{line}"
            );
            let deck = format!("* malformed Verilog-A include\n{line}\n.end\n");
            assert!(crate::Netlist::parse_validated(&deck).is_err(), "{line}");
        }
    }

    /// Six spellings, one directive; nothing outside the six.
    #[test]
    fn every_veriloga_source_spelling_parses_and_no_other_does() {
        for spelling in [
            ".va",
            ".veriloga",
            ".hdl",
            ".vams",
            ".verilog",
            ".ahdl_include",
        ] {
            for cased in [
                spelling.to_ascii_lowercase(),
                spelling.to_ascii_uppercase(),
                format!(".{}", capitalize(&spelling[1..])),
            ] {
                let include = crate::netlist::parse_veriloga_source_directive(&format!(
                    "{cased} model.va Amp"
                ))
                .unwrap_or_else(|| panic!("{cased} names a Verilog-A source"));
                assert_eq!(include.file_path, std::path::PathBuf::from("model.va"));
                assert_eq!(include.model_name.as_deref(), Some("Amp"), "{cased}");
            }
        }
        for spelling in [
            ".v",
            ".vam",
            ".vams2",
            ".vamsx",
            ".hdlx",
            ".verilogams",
            ".vaa",
            ".verilogaa",
            ".ahdl",
            ".ahdl_includes",
        ] {
            assert!(
                crate::netlist::parse_veriloga_source_directive(&format!("{spelling} model.va"))
                    .is_none(),
                "{spelling} must not name a Verilog-A source"
            );
        }
    }

    /// A SPICE deck's `.ahdl_include` loads its Verilog-A file as `.hdl`
    /// does. It used to fall through as an unknown dot-command, ignored with
    /// a warning, so the only thing the line asked for never happened.
    #[test]
    fn a_deck_ahdl_include_names_its_source_instead_of_being_ignored() {
        let netlist = crate::Netlist::parse(
            "* ahdl_include\n.ahdl_include \"models/amp.va\" Amp define=GAIN=2\nX1 in out Amp\n.end\n",
        )
        .expect("the deck parses");
        let [include] = netlist.veriloga_includes.as_slice() else {
            panic!("one source, saw {:?}", netlist.veriloga_includes);
        };
        assert_eq!(include.file_path, std::path::PathBuf::from("models/amp.va"));
        assert_eq!(include.model_name.as_deref(), Some("Amp"));
        assert!(
            netlist
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != "unsupported-dot-command"),
            "{:?}",
            netlist.diagnostics
        );
    }

    fn capitalize(word: &str) -> String {
        let mut characters = word.chars();
        match characters.next() {
            Some(first) => first.to_ascii_uppercase().to_string() + characters.as_str(),
            None => String::new(),
        }
    }

    #[test]
    fn subcircuit_body_parameter_names_cover_every_equals_spacing() {
        let fields = split_spice_fields(".param A=1 B =2 C= 3 D = 4");
        assert_eq!(subckt_body_param_names(&fields), ["A", "B", "C", "D"]);
        let fields = split_spice_fields(".PARAM  pwidthP  5.878 perim {2.1*pwidthP} E=5");
        assert_eq!(subckt_body_param_names(&fields), ["pwidthP", "perim", "E"]);
    }

    #[test]
    fn slash_comments_do_not_strip_urls() {
        assert_eq!(
            strip_inline_semicolon_comment_with_non_semicolon_comments(
                ".ends // SUBCKT sar_adc",
                true,
            )
            .trim_end(),
            ".ends"
        );
        assert_eq!(
            strip_inline_semicolon_comment_with_non_semicolon_comments(
                "A1 m file=https://example.test/model // comment",
                true,
            )
            .trim_end(),
            "A1 m file=https://example.test/model"
        );
        assert_eq!(
            strip_inline_semicolon_comment_with_non_semicolon_comments(
                "A1 m file=\"https://example.test/model // not a comment\" // comment",
                true,
            )
            .trim_end(),
            "A1 m file=\"https://example.test/model // not a comment\""
        );
    }

    #[test]
    fn dollar_global_nodes_do_not_start_inline_comments() {
        assert_eq!(
            strip_inline_semicolon_comment_with_non_semicolon_comments(
                "U1 NAND(2) $G_DPWR $G_DGND a b y",
                true,
            )
            .trim_end(),
            "U1 NAND(2) $G_DPWR $G_DGND a b y"
        );
        assert_eq!(
            strip_inline_semicolon_comment_with_non_semicolon_comments("R1 a b 1k $ comment", true)
                .trim_end(),
            "R1 a b 1k"
        );
        assert_eq!(
            strip_inline_semicolon_comment_with_non_semicolon_comments("V1$ 1 0 1", true)
                .trim_end(),
            "V1$ 1 0 1"
        );
        assert_eq!(
            strip_inline_semicolon_comment_with_non_semicolon_comments("V$ $ 0 1", false)
                .trim_end(),
            "V$ $ 0 1"
        );
        assert_eq!(
            strip_inline_semicolon_comment_with_non_semicolon_comments("V// // 0 1", false)
                .trim_end(),
            "V// // 0 1"
        );
    }

    /// ngspice ends a card at a `$` that follows a space, comma or tab, or
    /// opens the line, whatever comes after it, and reads a `#` line as a
    /// comment (inp_stripcomments_line in inpcom.c). Only `$ ` with a space
    /// after it used to count, so `1k $load` failed on a stray `$` field.
    #[test]
    fn dollar_comments_need_only_a_separator_before_them() {
        for (line, kept) in [
            ("R1 1 0 1k $load", "R1 1 0 1k"),
            ("C1 1 0 1p $Cload", "C1 1 0 1p"),
            ("R1 1 0 1k,$x", "R1 1 0 1k,"),
            ("R2 1 0 2k\t$1.5", "R2 1 0 2k"),
            ("$comment at line start", ""),
            ("  $indented comment", ""),
            ("#hash comment", ""),
            ("  #indented hash", ""),
            ("R4 1 0 8k$x", "R4 1 0 8k$x"),
            ("V1 1 0 \"a $b\"", "V1 1 0 \"a $b\""),
            (
                "U1 DFF(1) $G_DPWR $G_DGND $D_HI c k d q $D_NC dly",
                "U1 DFF(1) $G_DPWR $G_DGND $D_HI c k d q $D_NC dly",
            ),
            ("R5 $N_0001 0 1k $capture net", "R5 $N_0001 0 1k"),
        ] {
            assert_eq!(
                strip_inline_semicolon_comment_with_non_semicolon_comments(line, true).trim_end(),
                kept,
                "{line}"
            );
        }
        for line in ["R1 1 0 1k $load", "#node 1 0 1"] {
            assert_eq!(
                strip_inline_semicolon_comment_with_non_semicolon_comments(line, false),
                line,
                "Xyce keeps {line}"
            );
        }

        // ngspice 46 runs audit decks e2.cir and cm3.cir with these three
        // cards (I(V1) = -1 mA).
        let netlist = crate::Netlist::parse(
            "dollar comment\nV1 1 0 1\nR1 1 0 1k $load\nC1 1 0 1p $Cload\n#comment\n.op\n.end\n",
        )
        .unwrap();
        let names: Vec<_> = netlist
            .elements
            .iter()
            .map(|element| element.name.as_str())
            .collect();
        assert_eq!(names, ["V1", "R1", "C1"]);
        assert!(matches!(
            netlist.elements[1].kind,
            ElementKind::Resistor { value, .. } if value == 1.0e3
        ));
    }

    #[test]
    fn process_line_registers_authored_and_synthesized_rf_port_names() {
        let mut state = ParseState::new();
        process_line(
            "P1 OUT 0 DC 2 PORT=1 Z0=75",
            2,
            &NetlistSourceLocation::in_memory(2),
            &mut state,
        )
        .expect("real Xyce RF port parses");

        assert_eq!(state.elements.len(), 2);
        assert!(
            state.element_names.contains_canonical("P1"),
            "authored RF-port source name is registered"
        );
        assert!(
            state.element_names.contains_canonical("__RSPICE_P1_Z0"),
            "synthesized RF-port termination name is registered from the same append batch"
        );
    }

    #[test]
    fn failed_startup_cards_publish_neither_partial_values_nor_provenance() {
        for directive in [".IC", ".NODESET"] {
            let mut state = ParseState::new();
            process_line(
                &format!("{directive} V(kept)=2"),
                2,
                &NetlistSourceLocation::in_memory(2),
                &mut state,
            )
            .unwrap();
            process_line(
                &format!("{directive} V(partial)=1 V(failed)={{58/(TEMP-27)}} V(later)=3"),
                3,
                &NetlistSourceLocation::in_memory(3),
                &mut state,
            )
            .unwrap();
            assert_eq!(state.startup_directives.len(), 1);
            assert_eq!(state.initial_conditions.len() + state.node_sets.len(), 1);
            assert_eq!(
                state.startup_directives[0].entries[0].execution_node,
                "KEPT"
            );
            assert!(
                std::mem::take(&mut state.startup_cards)
                    .complete(&mut state, &NoAbort)
                    .unwrap_err()
                    .to_string()
                    .contains("Division by zero")
            );
        }
        let mut state = ParseState::new();
        process_line(
            ".INITCOND C1 IC=1 C2 IC={58/(TEMP-27)}",
            2,
            &NetlistSourceLocation::in_memory(2),
            &mut state,
        )
        .unwrap();
        assert!(state.device_initial_conditions.is_none());
        assert!(matches!(
            std::mem::take(&mut state.startup_cards).complete(&mut state, &NoAbort),
            Err(ParseWithAbortError::Parse(
                ParseError::DeviceInitialCondition(_)
            ))
        ));
    }

    #[test]
    fn process_line_reassembles_contiguous_xyce_device_name_punctuation() {
        let mut state = ParseState::new();
        process_line(
            "R+ IN 0 1",
            2,
            &NetlistSourceLocation::in_memory(2),
            &mut state,
        )
        .expect("punctuation-rich resistor name parses");

        assert_eq!(state.elements.len(), 1);
        assert_eq!(state.elements[0].name, "R+");
        assert!(state.element_names.contains_canonical("R+"));
    }

    #[test]
    fn process_line_ignores_unmatched_ends_like_xyce() {
        let mut state = ParseState::new();
        state.allow_unmatched_subckt_ends = true;
        state.enforce_subckt_end_names = false;
        process_line(
            ".ENDS redundant",
            2,
            &NetlistSourceLocation::in_memory(2),
            &mut state,
        )
        .expect("Xyce ignores an unmatched .ENDS card");

        assert!(state.subckt_stack.is_empty());
        assert!(state.elements.is_empty());
    }

    #[test]
    fn process_line_ignores_mismatched_ends_name_like_xyce() {
        let mut state = ParseState::new();
        state.allow_unmatched_subckt_ends = true;
        state.enforce_subckt_end_names = false;
        process_line(
            ".SUBCKT rlclump 1 2",
            2,
            &NetlistSourceLocation::in_memory(2),
            &mut state,
        )
        .expect("Xyce subcircuit declaration parses");
        process_line(
            ".ENDS lump",
            3,
            &NetlistSourceLocation::in_memory(3),
            &mut state,
        )
        .expect("Xyce closes the current subcircuit without name matching");

        assert!(state.subckt_stack.is_empty());
        assert_eq!(state.subcircuits.len(), 1);
        assert_eq!(state.subcircuits[0].name, "rlclump");
    }

    #[test]
    fn process_line_rejects_mismatched_ends_name_in_strict_dialect() {
        let mut state = ParseState::new();
        process_line(
            ".SUBCKT rlclump 1 2",
            2,
            &NetlistSourceLocation::in_memory(2),
            &mut state,
        )
        .expect("subcircuit declaration parses");
        let error = process_line(
            ".ENDS lump",
            3,
            &NetlistSourceLocation::in_memory(3),
            &mut state,
        )
        .expect_err("strict dialect rejects a mismatched .ENDS name");

        assert!(matches!(
            error,
            ParseError::Syntax { message, .. }
                if message.contains("does not match open .SUBCKT 'rlclump'")
        ));
        assert_eq!(state.subckt_stack.len(), 1);
    }
}

#[cfg(test)]
mod element_letter_tests {
    use super::super::{NetlistParseOptions, parse_netlist_with_options};
    use crate::config::ExpressionDialect;

    /// An `N` line is ngspice's Verilog-A (OSDI) instance. Xyce has no `N`
    /// element, and its dialect refuses the line as Xyce does.
    #[test]
    fn an_n_line_is_an_instance_except_in_the_xyce_dialect() {
        let deck = "N lines
N1 a 0 gain_cell
R1 a 0 1k
.end
";
        let ngspice = parse_netlist_with_options(deck, NetlistParseOptions::default());
        assert!(ngspice.is_ok(), "{ngspice:?}");
        let xyce = parse_netlist_with_options(
            deck,
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..NetlistParseOptions::default()
            },
        );
        let error = xyce.expect_err("Xyce has no N element").to_string();
        assert!(error.contains("Unknown element type: N"), "{error}");
    }
}

#[cfg(test)]
mod comment_rule_tests {
    use std::path::Path;

    use super::{SourceKind, comment_ranges, comment_start};

    fn comments(text: &str, kind: SourceKind) -> Vec<&str> {
        comment_ranges(text, kind)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn a_spice_line_is_a_comment_from_where_the_parser_stops_reading_it() {
        for (line, comment) in [
            ("R5 $N_0001 0 1k", None),
            ("U1 NAND(2) $G_DPWR $G_DGND a b y", None),
            ("R1 1 0 1k $load", Some("$load")),
            ("V1 1 0 'a;b'", None),
            ("R1 1 0 1k ; x", Some("; x")),
            ("R1 1 0 1k // x", Some("// x")),
            ("A1 m file=https://example.test/model", None),
            ("# hash", Some("# hash")),
            ("  * star", Some("* star")),
            ("  #indented", Some("#indented")),
        ] {
            for kind in [SourceKind::DeckRoot, SourceKind::Included] {
                assert_eq!(
                    comment_start(line, kind).map(|start| &line[start..]),
                    comment,
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn the_comments_are_what_the_parse_does_not_read() {
        let deck = "PSpice export\nV1 $N_0001 0 1\nR1 $N_0001 0 1k $load\n.op\n.end\n";
        let netlist = crate::Netlist::parse(deck).expect("the deck parses");
        assert_eq!(netlist.title, "PSpice export");
        assert!(
            netlist.elements[1].nodes[0].eq_ignore_ascii_case("$N_0001"),
            "{:?}",
            netlist.elements[1].nodes
        );
        assert_eq!(
            comments(deck, SourceKind::DeckRoot),
            ["PSpice export", "$load"]
        );
    }

    #[test]
    fn only_a_root_decks_first_line_is_a_title() {
        let text = "R1 a 0 1k\r\nR2 a 0 1k\r\n";
        assert_eq!(comments(text, SourceKind::DeckRoot), ["R1 a 0 1k"]);
        assert!(comments(text, SourceKind::Included).is_empty());
    }

    #[test]
    fn spectre_comments_are_the_front_ends_comment_pass() {
        let source = "// header\n\
                      simulator lang=spectre\n\
                      r1 (a b) resistor r=1k // load\n\
                      /* block\n   still */ c1 (a 0) capacitor c=1p\n\
                      * star line\n\
                      v1 (a 0) vsource dc=1 /* inline */ type=dc\n\
                      simulator lang=spice\n\
                      R2 a 0 1k ; spice\n";
        assert_eq!(
            comments(source, SourceKind::Spectre),
            [
                "// header",
                "// load",
                "/* block",
                "   still */",
                "* star line",
                "/* inline */",
                "; spice"
            ]
        );
        assert_eq!(
            comment_start("c1 (a 0) capacitor // x", SourceKind::Spectre),
            Some(19)
        );
        assert_eq!(comment_start("  * star", SourceKind::Spectre), Some(2));
        assert_eq!(
            comment_start("r1 (a b) resistor r=1k ; no", SourceKind::Spectre),
            None
        );
    }

    #[test]
    fn a_spectre_switch_in_a_spice_file_reads_the_rest_as_spectre() {
        let source = "* models\nsimulator lang=spectre\nmodel d1 diode is=1e-14 // spectre\n";
        let kind = SourceKind::of(Path::new("models.lib"), source, true);
        assert_eq!(kind, SourceKind::Included);
        assert_eq!(comments(source, kind), ["* models", "// spectre"]);
    }

    #[test]
    fn a_source_kind_is_read_from_its_path_and_text() {
        let spice = "* deck\nR1 a 0 1k\n";
        assert_eq!(
            SourceKind::of(Path::new("amp.SCS"), spice, true),
            SourceKind::Spectre
        );
        assert_eq!(
            SourceKind::of(Path::new("amp.sp"), spice, true),
            SourceKind::DeckRoot
        );
        assert_eq!(
            SourceKind::of(Path::new("amp.sp"), spice, false),
            SourceKind::Included
        );
    }
}
