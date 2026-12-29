//! A source declares its reading before includes or even inline comments are
//! interpreted. Scan only literal, unconditional .OPTIONS assignments in the
//! selected source. Never derive a parent's reading from the expanded text.
use super::*;
use crate::config::SpiceDialect;
use crate::netlist::{SpiceInputProfile, SpiceProfileDeclaration};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Declaration {
    pub(crate) profile: Option<SpiceInputProfile>,
    source_line: usize,
    repeat_line: usize,
    statistics_line: usize,
    line: usize,
    pub(crate) source: Option<crate::netlist::SourceSimulator>,
    pub(super) statistics: Option<StatisticalParamMode>,
    pub(super) repeat: Option<crate::netlist::ExpTrainDialect>,
}

impl Declaration {
    /// A prepared study re-reads its executable snapshot as a single deck.
    /// Without the source events, a child's setting becomes a root option.
    /// Accept equivalent declarations and refuse any change of reading.
    pub(crate) fn check_text_expansion(
        self,
        root: Self,
        path: &std::path::Path,
    ) -> Result<(), ParseError> {
        let profile = root.profile.unwrap_or_default();
        let source = root.source.or(profile.source());
        let repeat = root.repeat.unwrap_or(profile.repeat());
        let conflict = if self.profile.is_some_and(|local| local != profile) {
            Some(("RSPICE_DIALECT", self.line))
        } else if self.source.is_some() && self.source != source {
            Some(("RSPICE_SOURCE", self.source_line))
        } else if self.repeat.is_some_and(|local| local != repeat) {
            Some(("RSPICE_EXP_REPEAT", self.repeat_line))
        } else if self.statistics.is_some() && self.statistics != root.statistics {
            Some(("RSPICE_STATISTICS", self.statistics_line))
        } else if self.profile.is_some()
            && (self.source.or(profile.source()) != source
                || self.repeat.unwrap_or(profile.repeat()) != repeat)
        {
            // An explicit profile resets any inherited source/repeat overrides.
            Some(("RSPICE_DIALECT", self.line))
        } else {
            None
        };
        if let Some((key, line)) = conflict {
            return Err(ParseError::UnsupportedCapability {
                origin: NetlistSourceLocation::in_file(path, line),
                capability: "netlist.scoped_input_expansion",
                instance: None,
                detail: format!(
                    "{key} changes the reading of this include. A single expanded text deck cannot preserve that file's scope. Use rspice run on the original deck or use one input profile throughout."
                ),
            });
        }
        Ok(())
    }
}

pub(crate) fn expression_dialect(dialect: SpiceDialect) -> ExpressionDialect {
    match dialect {
        SpiceDialect::Xyce => ExpressionDialect::Xyce,
        SpiceDialect::BestAvailable | SpiceDialect::Ngspice => ExpressionDialect::Ngspice,
    }
}

/// A byte search keeps the normal case free of additional tokenization.
pub(crate) fn may_declare(input: &str) -> bool {
    input
        .match_indices('_')
        .any(|(i, _)| i >= 6 && input.as_bytes()[i - 6..i].eq_ignore_ascii_case(b"rspice"))
}

/// Map a span on the logical card to its physical lines and byte columns.
/// The reader joins trimmed segments with one space. Neither continuation
/// markers nor comments belong to the span. Return the first physical line.
fn physical_card_spans(
    lines: &[&str],
    first: usize,
    span: std::ops::Range<usize>,
    mut visit: impl FnMut(usize, std::ops::Range<usize>),
) -> usize {
    let mut start = 0;
    let mut physical = first;
    for (index, line) in lines.iter().enumerate().skip(first - 1) {
        let text = strip_inline_semicolon_comment_with_non_semicolon_comments(line, true);
        let mut segment = text.trim();
        if segment.is_empty() || segment.starts_with('*') {
            continue;
        }
        if index + 1 != first {
            let Some(rest) = segment.strip_prefix('+') else {
                break;
            };
            segment = rest.trim();
        }
        let end = start + segment.len();
        if (start..end).contains(&span.start) {
            physical = index + 1;
        }
        if span.start < end && start < span.end {
            let column = text.trim_end().len() - segment.len();
            visit(
                index,
                column + span.start.saturating_sub(start)..column + span.end.min(end) - start,
            );
        }
        if end >= span.end {
            break;
        }
        start = end + 1;
    }
    physical
}

/// Materialize an explicit caller choice into a deck prepared for later
/// parsing. Only valid, unconditional root assignments may be superseded.
/// Keep every other byte, including the original source line boundaries.
/// None leaves the input intact, including any errors the parser must report.
#[doc(hidden)]
pub fn mask_overridden_spice_dialect(input: &str, options: &str) -> Option<String> {
    if !may_declare(options) || !may_declare(input) {
        return None;
    }
    declaration(&options.lines().collect::<Vec<_>>(), 0, &NoAbort)
        .ok()??
        .profile?;

    let declarations = root_declarations(input, false)?;
    declarations.profile?;
    let mut prepared = input.as_bytes().to_vec();
    for span in declarations.spans {
        prepared[span].fill(b' ');
    }
    String::from_utf8(prepared).ok()
}

/// Editable declarations from the active root of a SPICE deck. A separately
/// stated RSPICE_SOURCE remains independent of the input profile.
#[derive(Debug, Default)]
pub struct RootSpiceDeclarations {
    pub profile: Option<SpiceInputProfile>,
    pub source: Option<crate::netlist::SourceSimulator>,
    spans: Vec<std::ops::Range<usize>>,
}

impl RootSpiceDeclarations {
    /// Byte ranges of the RSPICE_DIALECT values, in source order.
    pub fn values(&self) -> &[std::ops::Range<usize>] {
        &self.spans
    }
}

/// Find profile values with the same scope and continuation rules used by
/// the parser. Invalid or conflicting declarations cannot be safely edited.
pub fn root_spice_declarations(input: &str) -> Option<RootSpiceDeclarations> {
    root_declarations(input, true)
}

fn root_declarations(input: &str, values_only: bool) -> Option<RootSpiceDeclarations> {
    if !may_declare(input) {
        return Some(RootSpiceDeclarations::default());
    }
    // Read the same root as include expansion. Omitted library sections
    // retain blank physical lines, so original line numbers still match.
    let (selected, _) = crate::netlist::read_library_sections(input, &[]).ok()?;
    let lines = selected.lines().collect::<Vec<_>>();
    let mut spans = Vec::new();
    let declared = scan_declaration(&lines, 1, &NoAbort, |line, assignment, value| {
        let span = if values_only { value } else { assignment };
        spans.push((line, span));
    })
    .ok()?
    .unwrap_or_default();
    let mut result = RootSpiceDeclarations {
        profile: declared.profile,
        source: declared.source,
        spans: Vec::with_capacity(spans.len()),
    };
    if spans.is_empty() {
        return Some(result);
    }

    let mut position = 0;
    let starts = input
        .split_inclusive('\n')
        .map(|line| {
            let start = position;
            position += line.len();
            start
        })
        .collect::<Vec<_>>();
    for (first, span) in spans {
        physical_card_spans(&lines, first, span, |index, columns| {
            let offset = starts[index];
            result
                .spans
                .push(offset + columns.start..offset + columns.end);
        });
    }
    Some(result)
}

pub(crate) fn declaration(
    lines: &[&str],
    body_start: usize,
    abort: &dyn AbortSignal,
) -> Result<Option<Declaration>, ParseWithAbortError> {
    scan_declaration(lines, body_start, abort, |_, _, _| {})
}

fn scan_declaration(
    lines: &[&str],
    body_start: usize,
    abort: &dyn AbortSignal,
    mut profile_span: impl FnMut(usize, std::ops::Range<usize>, std::ops::Range<usize>),
) -> Result<Option<Declaration>, ParseWithAbortError> {
    let mut declared = Declaration::default();
    let mut in_control = false;
    let mut ended = false;
    let mut conditional_depth = 0usize;
    // Use the shared comment subset. The marker must be visible without
    // depending on the reading it is meant to select.
    for_each_card_line_with_abort(
        lines,
        body_start,
        true,
        false,
        |head| {
            head.starts_with('.')
                && (is_options_head(head)
                    || head.eq_ignore_ascii_case(".control")
                    || head.eq_ignore_ascii_case(".endc")
                    || head.eq_ignore_ascii_case(".end")
                    || head.eq_ignore_ascii_case(".alter")
                    || conditionals::parse_conditional_directive(head).is_some())
        },
        abort,
        |text, line| {
            if ended {
                return Ok(());
            }
            let head = text.split_whitespace().next().unwrap_or("");
            if in_control {
                in_control = !head.eq_ignore_ascii_case(".endc");
                return Ok(());
            }
            in_control = head.eq_ignore_ascii_case(".control");
            if let Some(directive) = conditionals::parse_conditional_directive(text) {
                use conditionals::ConditionalDirective;
                match directive {
                    ConditionalDirective::If(_) => conditional_depth += 1,
                    ConditionalDirective::EndIf => {
                        conditional_depth = conditional_depth.saturating_sub(1)
                    }
                    _ => {}
                }
                return Ok(());
            }
            if (head.eq_ignore_ascii_case(".end") || head.eq_ignore_ascii_case(".alter"))
                && conditional_depth == 0
            {
                ended = true;
                return Ok(());
            }
            if !is_options_head(head) || !may_declare(text) {
                return Ok(());
            }
            let tokens = tokenize(text).map_err(|error| lex_to_parse_error(error, line))?;
            let mut stream = TokenStream::new(tokens);
            while !stream.is_eof() {
                if !matches!(stream.peek().kind, TokenKind::Ident(_)) {
                    stream.advance();
                    continue;
                }
                let offset = stream.peek().span.start;
                let (key, _) = expect_option_key(&mut stream, line)?;
                let has_equals = stream.consume(&TokenKind::Equals);
                if !has_equals && option_package_key_is_known(&key.to_ascii_uppercase()) {
                    // RSPICE_DIALECT is a global option only.
                    break;
                }
                let TokenKind::Ident(value) = &stream.peek().kind else {
                    continue; // The ordinary option reader reports invalid values.
                };
                let key = key.to_ascii_uppercase();
                if !matches!(
                    key.as_str(),
                    "RSPICE_DIALECT" | "RSPICE_SOURCE" | "RSPICE_EXP_REPEAT" | "RSPICE_STATISTICS"
                ) {
                    if has_equals {
                        stream.advance();
                    }
                    continue;
                }
                let card_start = line;
                let line = physical_card_spans(lines, card_start, offset..offset + 1, |_, _| {});
                if conditional_depth != 0 {
                    return Err(ParseError::Syntax {
                        line,
                        message: format!("{key} cannot be conditional. Declare it outside .IF"),
                    });
                }
                let dialect = match key.as_str() {
                    "RSPICE_SOURCE" => {
                        declared.source = source_simulator_named(value);
                        declared.source_line = line;
                        None
                    }
                    "RSPICE_EXP_REPEAT" => {
                        declared.repeat = exp_train_dialect_named(value);
                        declared.repeat_line = line;
                        None
                    }
                    "RSPICE_STATISTICS" => {
                        declared.statistics = statistical_mode_named(value);
                        declared.statistics_line = line;
                        None
                    }
                    _ => SpiceInputProfile::named(value),
                };
                let value = stream.peek().span.start..stream.peek().span.end;
                stream.advance();
                let Some(dialect) = dialect else {
                    continue;
                };
                profile_span(card_start, offset..value.end, value);
                if dialect == SpiceInputProfile::Xyce
                    && (xyce_physical_line_is_comment(lines[card_start - 1])
                        || xyce_physical_line_is_comment(lines[line - 1]))
                {
                    return Err(ParseError::Syntax { line, message:
                        "An indented RSPICE_DIALECT=XYCE would be a comment. Start .OPTIONS in column one".into() });
                }
                if let Some(first) = declared.profile {
                    if first != dialect {
                        return Err(ParseError::Syntax {
                            line,
                            message: format!(
                                "RSPICE_DIALECT={} conflicts with {} on line {}",
                                dialect.name(),
                                first.name(),
                                declared.line
                            ),
                        });
                    }
                } else {
                    declared.profile = Some(dialect);
                    declared.line = line;
                }
            }
            Ok(())
        },
    )?;
    if let (Some(profile), Some(source)) = (declared.profile, declared.source)
        && profile.source().is_some_and(|selected| source != selected)
    {
        return Err(ParseError::Syntax {
            line: declared.source_line,
            message: format!(
                "RSPICE_SOURCE={source:?} conflicts with RSPICE_DIALECT={} on line {}",
                profile.name(),
                declared.line
            ),
        }
        .into());
    }
    Ok((declared != Declaration::default()).then_some(declared))
}

pub(super) fn resolve(
    input: &str,
    lines: &[&str],
    body_start: usize,
    schedule: Option<&SourceEventSchedule>,
    options: &mut NetlistParseOptions,
    abort: &dyn AbortSignal,
) -> Result<
    (
        Declaration,
        Vec<ParseDiagnostic>,
        Vec<SpiceProfileDeclaration>,
    ),
    ParseWithAbortError,
> {
    let mut profiles = Vec::new();
    let (declared, path) = match schedule {
        Some(schedule) => {
            let mut root = None;
            for (i, event) in schedule.events.values().flatten().enumerate() {
                poll_parse_abort(abort, i)?;
                if let ExpandedSourceItem::EnterSource { path, declaration } = event {
                    if root.is_none() {
                        root = Some((*declaration, Some(path)));
                    }
                    if let Some(declaration) = declaration
                        && let Some(profile) = declaration.profile
                    {
                        profiles.push(SpiceProfileDeclaration {
                            profile,
                            origin: NetlistSourceLocation::in_file(path, declaration.line),
                            root: i == 0,
                        });
                    }
                }
            }
            root.unwrap_or_default()
        }
        None if may_declare(input) => {
            let declared = declaration(lines, body_start, abort)?;
            if let Some(declaration) = declared
                && let Some(profile) = declaration.profile
            {
                profiles.push(SpiceProfileDeclaration {
                    profile,
                    origin: NetlistSourceLocation::in_memory(declaration.line),
                    root: true,
                });
            }
            (declared, None)
        }
        None => (None, None),
    };
    let mut warnings = Vec::new();
    let mut declared = declared.unwrap_or_default();
    let caller = options.caller_profile();
    let origin = |line| {
        path.map_or_else(
            || NetlistSourceLocation::in_memory(line),
            |path| NetlistSourceLocation::in_file(path, line),
        )
    };
    if let Some(explicit) = caller {
        if let Some(root) = declared.profile
            && explicit != root
        {
            warnings.push(ParseDiagnostic::warning_at(
                origin(declared.line),
                "spice-dialect-overridden",
                format!(
                    "Caller override --spice-dialect {} takes precedence over RSPICE_DIALECT={}",
                    explicit.name(),
                    root.name()
                ),
            ));
        }
        if let (Some(selected), Some(source)) = (explicit.source(), declared.source)
            && source != selected
        {
            warnings.push(ParseDiagnostic::warning_at(
                origin(declared.source_line),
                "spice-source-overridden",
                format!("Caller override --spice-dialect {} takes precedence over RSPICE_SOURCE={source:?}", explicit.name()),
            ));
        }
    }
    if let Some(profile) = caller.or(declared.profile) {
        options.spice_profile = Some(profile);
        options.spice_dialect = Some(profile.dialect());
        options.expression_dialect = expression_dialect(profile.dialect());
        declared.source = profile.source().or(declared.source);
        declared.repeat.get_or_insert(profile.repeat());
    }
    Ok((declared, warnings, profiles))
}

/// Settings that apply to all source readings independently of declaration
/// precedence. An explicit statistical policy also outranks the Xyce default.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Defaults {
    pub(super) profile: SpiceInputProfile,
    pub(super) repeat: crate::netlist::ExpTrainDialect,
    pub(super) source: Option<crate::netlist::SourceSimulator>,
    pub(super) statistical_mode: StatisticalParamMode,
    pub(super) nominal_xyce: bool,
}

#[derive(Debug, Copy, Clone)]
pub(super) struct Reading {
    pub(super) dialect: SpiceDialect,
    pub(super) expressions: ExpressionDialect,
}

impl Reading {
    pub(super) fn install(self, state: &mut ParseState) {
        let Self {
            dialect,
            expressions,
        } = self;
        state.spice_dialect = dialect;
        state.allow_unmatched_subckt_ends = expressions == ExpressionDialect::Xyce;
        let defaults = &state.dialect_defaults;
        let reading = crate::netlist::expr::FunctionProbeOperands::for_deck(
            dialect,
            expressions,
            defaults.source,
        );
        let statistics = if defaults.nominal_xyce && dialect == SpiceDialect::Xyce {
            StatisticalParamMode::Nominal
        } else {
            defaults.statistical_mode
        };
        let apply = |params: &mut ParamContext| {
            params.set_expression_dialect(expressions);
            params.set_exp_train_dialect(defaults.repeat);
            params.source_rules = crate::netlist::SourceRules::new(dialect, defaults.source);
            // A legacy QSPICE source marker alone selects omitted defaults.
            // Leave the surrounding dialect's expression grammar intact.
            params.source_profile = defaults
                .profile
                .source()
                .filter(|s| Some(*s) == defaults.source);
            params.qspice_operators =
                params.source_profile == Some(crate::netlist::SourceSimulator::Qspice);
            params.set_ltspice_operators(
                defaults.source == Some(crate::netlist::SourceSimulator::Ltspice),
            );
            params.set_signed_pwl_times(dialect != SpiceDialect::BestAvailable);
            params.set_function_probe_operands(reading);
            params.set_statistical_mode(statistics);
        };
        apply(&mut state.params);
        for frame in &mut state.subckt_stack {
            apply(&mut frame.local_params);
        }
    }
}

/// A source can contribute a continuation of its parent's logical card.
/// Switch this context *after* the previous logical card has been read.
pub(super) struct Scope {
    parent: Reading,
    defaults: Defaults,
    _numbers: crate::spice_number::NumberReadingScope,
}

impl Scope {
    pub(super) fn enter(state: &mut ParseState, declaration: Declaration) -> Self {
        let parent = Reading {
            dialect: state.spice_dialect,
            expressions: state.params.expression_dialect(),
        };
        let defaults = state.dialect_defaults;
        if let Some(profile) = declaration.profile {
            state.dialect_defaults.profile = profile;
            state.dialect_defaults.source = profile.source();
            state.dialect_defaults.repeat = profile.repeat();
        }
        if let Some(source) = declaration.source {
            state.dialect_defaults.source = Some(source);
        }
        if let Some(statistics) = declaration.statistics {
            state.dialect_defaults.nominal_xyce = false;
            state.dialect_defaults.statistical_mode = statistics;
        }
        if let Some(repeat) = declaration.repeat {
            state.dialect_defaults.repeat = repeat;
        }
        let local = declaration.profile.map(SpiceInputProfile::dialect);
        let dialect = local.unwrap_or(parent.dialect);
        Reading {
            dialect,
            expressions: local.map_or(parent.expressions, expression_dialect),
        }
        .install(state);
        let _numbers = crate::spice_number::read_numbers_as(crate::netlist::number_reading(
            dialect,
            state.dialect_defaults.source,
        ));
        Self {
            parent,
            defaults,
            _numbers,
        }
    }

    pub(super) fn leave(self, state: &mut ParseState) {
        state.dialect_defaults = self.defaults;
        self.parent.install(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn parse(deck: &str, caller: Option<SpiceDialect>, path: bool) -> Netlist {
        let options = NetlistParseOptions {
            spice_dialect: caller,
            ..Default::default()
        };
        if path {
            Netlist::parse_with_path_and_options(deck, Path::new("root.cir"), options).unwrap()
        } else {
            Netlist::parse_with_options(deck, options).unwrap()
        }
    }

    #[test]
    fn root_dialect_precedes_comments_and_expressions_even_on_late_continuations() {
        for path in [false, true] {
            let source = "title\n.param p={log(100)}\n .param q=3\n.opts reltol=.001\n+ rspice_dialect=xyce\n.end\n";
            let xyce = parse(source, None, path);
            assert_eq!(xyce.parse_dialect(), SpiceDialect::Xyce);
            assert_eq!(xyce.params.get("p"), Some(2.0));
            assert_eq!(xyce.params.get("q"), None);
            let native = parse(source, Some(SpiceDialect::BestAvailable), path);
            assert_eq!(native.parse_dialect(), SpiceDialect::BestAvailable);
            assert_eq!(
                native.options.spice_dialect,
                Some(SpiceDialect::BestAvailable)
            );
            assert_eq!(native.params.get("p"), Some(100f64.ln()));
            assert_eq!(native.params.get("q"), Some(3.0));
            let warning = native
                .diagnostics
                .iter()
                .find(|d| d.code == "spice-dialect-overridden")
                .unwrap();
            assert_eq!(warning.line, 5);
            assert!(warning.message.contains("rspice") && warning.message.contains("xyce"));
            let replay = native
                .replay_root_source_with_parameter_overrides_and_abort(
                    source,
                    NetlistParseOptions::default(),
                    &[],
                    &NoAbort,
                )
                .unwrap();
            assert_eq!(replay.params.get("p"), Some(100f64.ln()));
        }
    }

    #[test]
    fn root_dialect_ignores_titles_comments_controls_and_trailing_text() {
        let source = ".options rspice_dialect=xyce\n* .options rspice_dialect=xyce\n.param p={log(100)} ; rspice_dialect=xyce\n.end\n.options rspice_dialect=xyce\n";
        for path in [false, true] {
            let netlist = parse(source, None, path);
            assert_eq!(netlist.options.spice_dialect, None);
            assert_eq!(netlist.params.get("p"), Some(100f64.ln()));
        }
    }

    #[test]
    fn continuation_origins_survive_comments_and_case_normalization() {
        let deck = "title\n.options reltol=.001\n* source\n+  rspice_dialect=BEST\n.end\n";
        for path in [false, true] {
            let netlist = parse(deck, None, path);
            let declarations = &netlist.ast_overlay().profile_declarations;
            assert_eq!(declarations.len(), 1);
            assert_eq!(declarations[0].origin.line, 4);
            assert_eq!(declarations[0].profile.name(), "rspice");
        }
    }

    #[test]
    fn indented_xyce_include_comments_do_not_open_paths() {
        let deck = "title\n .include missing.inc\n.options rspice_dialect=xyce\n.end\n";
        let netlist = parse(deck, None, true);
        assert_eq!(netlist.parse_dialect(), SpiceDialect::Xyce);
        assert!(netlist.included_source_paths.is_empty());
    }

    #[test]
    fn ambiguous_dialect_declarations_are_errors() {
        for (cards, why) in [
            (
                ".if (0)\n.options rspice_dialect=xyce\n.endif",
                "conditional",
            ),
            (
                ".options rspice_dialect=ngspice\n.options rspice_dialect=xyce",
                "conflicts",
            ),
            (
                ".options rspice_dialect=xyce rspice_dialect=best",
                "conflicts",
            ),
            (" .options rspice_dialect=xyce", "column one"),
        ] {
            let error = Netlist::parse(&format!("title\n{cards}\n.end\n")).unwrap_err();
            assert!(error.to_string().contains(why), "{error}");
        }
    }
    fn with_sources(deck: &str, caller: Option<SpiceDialect>, sources: &[(&str, &str)]) -> Netlist {
        let dir =
            std::env::temp_dir().join(format!("rspice-source-dialects-{}", std::process::id()));
        let editors: Vec<_> = sources
            .iter()
            .map(|(name, text)| (dir.join(name), (*text).into()))
            .collect();
        Netlist::parse_with_editor_sources_and_abort(
            deck,
            &dir.join("root.cir"),
            &[],
            &dir,
            &editors,
            NetlistParseOptions {
                spice_dialect: caller,
                ..Default::default()
            },
            &NoAbort,
        )
        .unwrap()
    }

    #[test]
    fn user_time_lists_follow_the_root_clock_policy_across_includes_and_overrides() {
        let first = 1e-9_f64;
        let second = f64::from_bits(first.to_bits() + 9);
        let third = f64::from_bits(first.to_bits() + 18);
        for (root, child, native) in [
            ("best", "xyce", true),
            ("xyce", "best", false),
            ("ngspice", "best", false),
        ] {
            let deck = format!(
                "clock lists\n.options output outputtimepoints={second:e},{second:e}\n\
                 .options timeint breakpoints={first:e}\n.inc child.inc\n\
                 .options rspice_dialect={root}\n.end"
            );
            let included = format!(
                ".options rspice_dialect={child}\n.options output outputtimepoints={first:e}\n\
                 .options timeint breakpoints={second:e}\n"
            );
            let netlist = with_sources(&deck, None, &[("child.inc", &included)]);
            let expected = if native {
                vec![first, second]
            } else {
                vec![first]
            };
            assert_eq!(netlist.options.output_time_points, expected);
            assert_eq!(netlist.options.timeint_breakpoints, expected);
            let overlay = crate::netlist::simulation_options_with_overrides(
                &format!("OUTPUT OUTPUTTIMEPOINTS={third:e}"),
                &netlist.params,
                &netlist.options,
                &NoAbort,
            )
            .unwrap();
            assert_eq!(overlay.output_time_points.len(), if native { 3 } else { 1 });
        }
    }

    #[test]
    fn editable_profile_values_exclude_comments_and_inactive_scopes() {
        let deck = "title RSPICE_DIALECT=xyce\r\n\
            .lib tt\r\n.options rspice_dialect=xyce\r\n.endl tt\r\n\
            .control\r\necho rspice_dialect=qspice\r\n.endc\r\n\
            .opts rspice_source=ltspice rspice_dialect ; β\r\n\
            + = NGSPICE ; rspice_dialect=qspice\r\n\
            .options rspice_dialect=ngspice\r\n.end\r\n.options rspice_dialect=qspice\r\n";
        let fields = root_spice_declarations(deck).unwrap();
        assert_eq!(fields.profile, Some(SpiceInputProfile::Ngspice));
        assert_eq!(
            fields.source,
            Some(crate::netlist::SourceSimulator::Ltspice)
        );
        let values = fields
            .values()
            .iter()
            .map(|span| &deck[span.clone()])
            .collect::<Vec<_>>();
        assert_eq!(values, ["NGSPICE", "ngspice"]);
        assert!(
            root_spice_declarations(
                "title\n.options rspice_dialect=xyce rspice_dialect=ngspice\n.end\n"
            )
            .is_none()
        );
    }

    #[test]
    fn studio_dialect_override_preserves_included_source_declarations() {
        let source =
            "title\n.options rspice_dialect=xyce\n.include child.inc\n.param outside={3^2}\n";
        let options = ".options\n+ RSPICE_DIALECT=NGSPICE";
        let prepared = mask_overridden_spice_dialect(source, options).unwrap();
        let netlist = with_sources(
            &format!("{prepared}{options}\n.end\n"),
            None,
            &[(
                "child.inc",
                ".options rspice_dialect=xyce\n.param child={3^2}\n",
            )],
        );
        assert_eq!(netlist.parse_dialect(), SpiceDialect::Ngspice);
        assert_eq!(netlist.params.get("outside"), Some(9.0));
        assert_eq!(netlist.params.get("child"), Some(0.0));
    }

    #[test]
    fn nested_dialects_inherit_and_restore_across_selected_sections_and_replay() {
        let deck =
            "title\n.param before={log(100)}\n.lib models.lib tt\n.param after={log(100)}\n.end\n";
        let sources = [
            (
                "models.lib",
                ".lib ss\n.options rspice_dialect=ngspice\n.endl ss\n.lib tt\n.param a={log(100)}\n .param ignored=1\n.inc inherit.inc\n.inc native.inc\n.param b={log(100)}\n.options rspice_dialect=xyce\n.endl tt\n",
            ),
            ("inherit.inc", ".param c={log(100)}\n"),
            (
                "native.inc",
                ".options rspice_dialect=ngspice\n.param d={log(100)}\n.param e=1x\n",
            ),
        ];
        for caller in [None, Some(SpiceDialect::BestAvailable)] {
            let netlist = with_sources(deck, caller, &sources);
            let check = |n: &Netlist| {
                assert_eq!(n.parse_dialect(), SpiceDialect::BestAvailable);
                assert_eq!(n.options.spice_dialect, caller);
                for name in ["before", "after", "d"] {
                    assert_eq!(n.params.get(name), Some(100f64.ln()), "{name}");
                }
                for name in ["a", "b", "c"] {
                    assert_eq!(n.params.get(name), Some(2.0), "{name}");
                }
                assert_eq!(n.params.get("e"), Some(1.0));
                assert_eq!(n.params.get("ignored"), None);
            };
            check(&netlist);
            let replay = netlist
                .replay_root_source_with_parameter_overrides_and_abort(
                    deck,
                    NetlistParseOptions::default(),
                    &[],
                    &NoAbort,
                )
                .unwrap();
            check(&replay);
        }
    }

    #[test]
    fn ltspice_and_qspice_profiles_bind_only_their_input_semantics() {
        use crate::netlist::{ExpTrainDialect, SourceSimulator};
        for (profile, source, repeat, power) in [
            (
                SpiceInputProfile::Ltspice,
                SourceSimulator::Ltspice,
                ExpTrainDialect::Ltspice,
                0.0,
            ),
            (
                SpiceInputProfile::Qspice,
                SourceSimulator::Qspice,
                ExpTrainDialect::Qspice,
                9.0,
            ),
        ] {
            let deck = format!(
                "title\n.param a={{3^2}}\n.options rspice_dialect={}\n.end\n",
                profile.name()
            );
            let check = |netlist: &Netlist| {
                assert_eq!(netlist.ast_overlay().input_profile, profile);
                assert_eq!(netlist.parse_dialect(), SpiceDialect::BestAvailable);
                assert_eq!(netlist.params.get("a"), Some(power));
                assert_eq!(netlist.options.source_simulator, Some(source));
                assert_eq!(netlist.params.exp_train_dialect(), repeat);
            };
            check(&Netlist::parse(&deck).unwrap());
            let losing = "title\n.param a={3^2}\n.options rspice_dialect=ngspice\n.end\n";
            let parsed = Netlist::parse_with_options(
                losing,
                NetlistParseOptions {
                    spice_profile: Some(profile),
                    ..Default::default()
                },
            )
            .unwrap();
            check(&parsed);
            check(
                &parsed
                    .replay_root_source_with_parameter_overrides_and_abort(
                        losing,
                        NetlistParseOptions::default(),
                        &[],
                        &NoAbort,
                    )
                    .unwrap(),
            );
            let declarations = &parsed.ast_overlay().profile_declarations;
            assert_eq!(declarations.len(), 1);
            assert_eq!(declarations[0].profile, SpiceInputProfile::Ngspice);
            assert_eq!(declarations[0].origin.line, 3);
            assert!(declarations[0].root);
        }
    }

    #[test]
    fn pwl_tables_keep_their_profiles_through_includes_and_subcircuits() {
        use crate::netlist::PwlDataRule::{Ltspice, Qspice};

        let deck = "profiles\n.options rspice_dialect=ltspice\n.inc local.inc\n.param later=2\n\
                    X1 b 0 cell\nVroot r 0 PWL FILE=\"drive.csv\"\n.end\n";
        let library = ".options rspice_dialect=qspice\n\
                       V1 a 0 PWL(0 0 2 10 1 4 {later} 1 3 0)\n\
                       .subckt cell p n params: wait=1\n\
                       I2 p n PWL FILE=\"drive.csv\" TD={wait}\n.ends\n";
        let netlist = with_sources(deck, None, &[("local.inc", library)]);
        let mut seen = 0;
        for element in crate::netlist::flatten_netlist(&netlist).unwrap() {
            match element.kind {
                ElementKind::VoltageSource(SourceSpec::Pwl { points, .. }) => {
                    assert_eq!(points, [(0.0, 0.0), (2.0, 5.0), (3.0, 0.0)]);
                }
                ElementKind::CurrentSource(SourceSpec::PwlFile {
                    data_rule, delay, ..
                }) => {
                    assert_eq!((data_rule, delay), (Qspice, 1.0));
                }
                ElementKind::VoltageSource(SourceSpec::PwlFile { data_rule, .. }) => {
                    assert_eq!(data_rule, Ltspice);
                }
                _ => continue,
            }
            seen += 1;
        }
        assert_eq!(seen, 3);
    }

    #[test]
    fn sine_bursts_keep_their_own_profile_through_flattening() {
        use crate::netlist::SinTimingRule::{Dialect, Ltspice, Qspice};

        let deck = "profiles\n.options rspice_source=ltspice\n.inc local.inc\n.param turns=1.25\n\
                    X1 b 0 cell\nVroot x 0 sin(0 1 1k 0 1 0 1)\n.end\n";
        for (name, expected) in [("ltspice", Ltspice), ("qspice", Qspice)] {
            let library = format!(
                ".options rspice_dialect={name}\nV1 a 0 sin(0 1 1k 0 1 0 {{turns}})\n\
                 .subckt cell p n params: ncyc=1.25\nI2 p n sin(0 1 1k 0 1 0 {{ncyc}})\n.ends\n"
            );
            let netlist = with_sources(deck, None, &[("local.inc", &library)]);
            let mut seen = 0;
            for e in crate::netlist::flatten_netlist(&netlist).unwrap() {
                if let ElementKind::VoltageSource(SourceSpec::Sin {
                    cycles: Some(n),
                    timing_rule,
                    ..
                })
                | ElementKind::CurrentSource(SourceSpec::Sin {
                    cycles: Some(n),
                    timing_rule,
                    ..
                }) = e.kind
                {
                    assert_eq!(timing_rule, if n == 1.0 { Dialect } else { expected });
                    seen += 1;
                }
            }
            assert_eq!(seen, 3);
        }
    }

    #[test]
    fn pulse_timing_uses_the_selected_profile_including_deferred_sources() {
        use crate::netlist::PulseTimingRule::{Dialect, Qspice};
        let timing = |netlist: &Netlist| {
            let mut pulses = crate::netlist::flatten_netlist(netlist)
                .unwrap()
                .iter()
                .filter_map(|e| match &e.kind {
                    ElementKind::VoltageSource(SourceSpec::Pulse {
                        delay,
                        width,
                        period,
                        pulse_count,
                        timing_rule,
                        ..
                    })
                    | ElementKind::CurrentSource(SourceSpec::Pulse {
                        delay,
                        width,
                        period,
                        pulse_count,
                        timing_rule,
                        ..
                    }) => Some(([*delay, *width, *period, *pulse_count], *timing_rule)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            pulses.sort_by(|(a, _), (b, _)| a[1].total_cmp(&b[1]));
            pulses
        };
        let deck = "profiles\n.inc local.inc\n.param later=15\nX1 c 0 cell span=17\n\
                    Vroot x 0 pulse(0 1 -3 1 1 19 10 .5)\n.end\n";
        for (profile, delay, count) in [("ltspice", 0., 1.), ("qspice", -3., 0.5)] {
            let parsed = |width| {
                if profile == "qspice" {
                    ([delay, width, 10., count], Qspice)
                } else {
                    ([delay, width, width + 2., count], Dialect)
                }
            };
            let library = format!(
                ".options rspice_dialect={profile}\nV1 a 0 pulse(0 1 -3 1 1 {{later}} 10 .5)\n\
                 .subckt cell p n params: span=12\nI2 p n pulse(0 1 -3 1 1 {{span}} 10 .5)\n.ends\n"
            );
            let netlist = with_sources(deck, None, &[("local.inc", &library)]);
            assert_eq!(
                timing(&netlist),
                [parsed(15.), parsed(17.), ([-3., 19., 10., 0.5], Dialect)]
            );
            let replay = netlist
                .replay_root_source_with_parameter_overrides_and_abort(
                    deck,
                    NetlistParseOptions::default(),
                    &[ParameterOverride {
                        name: "later".into(),
                        value: 16.,
                        global: false,
                        direction: false,
                        reach: false,
                    }],
                    &NoAbort,
                )
                .unwrap();
            assert_eq!(timing(&replay)[0], parsed(16.));

            // A source marker alone must preserve explicit arguments.
            let source = format!(
                "card\nV1 a 0 pulse(0 1 -3 1 1 17 10 .5)\n.options rspice_source={profile}\n.end"
            );
            let legacy = Netlist::parse(&source).unwrap();
            assert_eq!(timing(&legacy), [([-3., 17., 10., 0.5], Dialect)]);
            let selected = Netlist::parse_with_options(
                &source.replace(&format!("rspice_source={profile}"), "rspice_dialect=rspice"),
                NetlistParseOptions {
                    spice_profile: SpiceInputProfile::named(profile),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(timing(&selected), [parsed(17.)]);
            assert_ne!(
                selected.params.checkpoint_semantic_snapshot(),
                legacy.params.checkpoint_semantic_snapshot()
            );
        }
    }

    #[test]
    fn ltspice_zero_pulse_edges_follow_the_authored_intervals() {
        // The reference batch reports both limits independently of TSTEP.
        let pulse = |fields: &str, option: &str| {
            let deck = Netlist::parse(&format!(
                "pulse edges\nV1 a 0 PULSE(0 1 1n {fields})\n.options {option}\n.end"
            ))
            .unwrap();
            let flat = crate::netlist::flatten_netlist(&deck).unwrap();
            let ElementKind::VoltageSource(SourceSpec::Pulse {
                rise,
                fall,
                period,
                pulse_count,
                ..
            }) = flat[0].kind
            else {
                panic!("expected PULSE");
            };
            (rise, fall, period, pulse_count)
        };
        let profile = "rspice_dialect=ltspice";
        for (fields, rise_ns, fall_ns) in [
            ("0 0 7n 10n", 0.3, 0.3),
            ("0 0 3n 10n", 0.3, 0.3),
            ("0 1n 7n 10n", 0.2, 1.0),
            ("1n 0 0 10n", 1.0, 0.9),
            ("0 1n 7n", 0.7, 1.0),
            ("1n 0", 1.0, 0.1),
            ("0 0", 10.0, 10.0),
        ] {
            let (rise, fall, _, _) = pulse(fields, profile);
            assert!((rise * 1e9 - rise_ns).abs() < 1e-12, "{fields}: TR={rise}");
            assert!((fall * 1e9 - fall_ns).abs() < 1e-12, "{fields}: TF={fall}");
        }
        let (rise, fall, period, _) = pulse("0 0 7n 5n", profile);
        assert!(rise > 0.0 && rise < 2e-24 && fall == rise);
        assert!(period > 7e-9 && period < 7.0000000000001e-9);
        assert_eq!(pulse("0 0 0 0 3", profile), (10e-9, 10e-9, 0.0, 1.0));
        assert_eq!(pulse("0", profile).0, 10e-9);
        assert!(pulse("0", profile).1.is_nan());
        for option in ["rspice_source=ltspice", "rspice_dialect=rspice"] {
            let (rise, fall, _, _) = pulse("0 0 7n 10n", option);
            assert_eq!((rise, fall), (0.0, 0.0));
        }
    }

    #[test]
    fn mixed_sources_bind_constant_omitted_fields_including_deferred_cards() {
        let deck = "title\n.inc local.inc\n.param next=1\nX1 c 0 pulse_cell\n.end\n";
        let netlist = with_sources(
            deck,
            None,
            &[(
                "local.inc",
                ".options rspice_dialect=ltspice\nV1 a 0 pulse(0 1 0 1n 1n)\nV2 b 0 pulse(0 {next} 0 1n 1n)\n.subckt pulse_cell p n\nV3 p n pulse(0 1 0 1n 1n)\n.ends\nV4 d 0 pulse(0 1 0 1n 1n 2n 3n)\n",
            )],
        );
        let flat = crate::netlist::flatten_netlist(&netlist).unwrap();
        let mut widths = flat
            .iter()
            .filter_map(|e| match e.kind {
                ElementKind::VoltageSource(SourceSpec::Pulse { width, .. }) => Some(width),
                _ => None,
            })
            .collect::<Vec<_>>();
        widths.sort_by(f64::total_cmp);
        assert_eq!(widths, [0.0, 0.0, 0.0, 2e-9]);
    }

    #[test]
    fn mixed_sources_do_not_guess_a_different_time_basis() {
        let dir =
            std::env::temp_dir().join(format!("rspice-omitted-source-{}", std::process::id()));
        let sources = [(
            dir.join("local.inc"),
            ".options rspice_dialect=ngspice\nV1 a 0 SIN(0 1)\n".into(),
        )];
        let error = Netlist::parse_with_editor_sources_and_abort(
            "title\n.inc local.inc\n.end\n",
            &dir.join("deck.cir"),
            &[],
            &dir,
            &sources,
            NetlistParseOptions::default(),
            &NoAbort,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("local.inc")
                && error.contains("V1")
                && error.contains("FREQ")
                && error.contains("TSTOP"),
            "{error}"
        );
    }

    #[test]
    fn profile_and_legacy_source_conflicts_are_diagnosed() {
        use crate::netlist::SourceSimulator;
        let deck = "title\n.options rspice_dialect=ltspice\n.options rspice_source=qspice\n.end\n";
        let error = Netlist::parse(deck).unwrap_err().to_string();
        assert!(
            error.contains("conflicts") && error.contains("line 2"),
            "{error}"
        );
        let losing = "title\n.options rspice_source=qspice rspice_exp_repeat=qspice\n.end\n";
        let netlist = Netlist::parse_with_options(
            losing,
            NetlistParseOptions {
                spice_profile: Some(SpiceInputProfile::Ltspice),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            netlist.options.source_simulator,
            Some(SourceSimulator::Ltspice)
        );
        assert_eq!(
            netlist.params.exp_train_dialect(),
            crate::netlist::ExpTrainDialect::Qspice
        );
        assert!(
            netlist
                .diagnostics
                .iter()
                .any(|d| d.code == "spice-source-overridden")
        );
    }

    #[test]
    fn selected_profile_origins_and_local_operators_survive_replay() {
        let deck =
            "title\n.lib lib.lib ss\n.param outside={3^2}\n.options rspice_dialect=ltspice\n.end\n";
        let sources = [(
            "lib.lib",
            ".lib tt\n.options rspice_dialect=xyce\n.endl tt\n.lib ss\n.options rspice_dialect=best_available\n.param inside={3^2}\n.endl ss\n",
        )];
        let netlist = with_sources(deck, None, &sources);
        let replay = netlist
            .replay_root_source_with_parameter_overrides_and_abort(
                deck,
                NetlistParseOptions::default(),
                &[],
                &NoAbort,
            )
            .unwrap();
        for n in [&netlist, &replay] {
            assert_eq!(n.params.get("outside"), Some(0.0));
            assert_eq!(n.params.get("inside"), Some(9.0));
            let declarations = &n.ast_overlay().profile_declarations;
            assert_eq!(declarations.len(), 2);
            assert_eq!(declarations[0].profile.name(), "ltspice");
            assert_eq!(declarations[0].origin.line, 4);
            assert!(declarations[0].root);
            assert_eq!(declarations[1].profile.name(), "rspice");
            assert_eq!(declarations[1].origin.line, 5);
            assert!(
                declarations[1]
                    .origin
                    .path
                    .as_ref()
                    .unwrap()
                    .ends_with("lib.lib")
            );
            assert!(!declarations[1].root);
        }
    }

    #[test]
    fn ltspice_source_selects_operators_before_the_first_expression() {
        let deck = "title\n.param a={3^2}\n.options rspice_source=ltspice\n.end\n";
        for path in [false, true] {
            let netlist = parse(deck, None, path);
            assert_eq!(netlist.params.get("a"), Some(0.0));
        }
    }

    #[test]
    fn legacy_markers_do_not_change_parent_operators_or_random_policy() {
        let deck = "title\n.param before={3^2}\n.inc local.inc\n.param after={3^2}\n.end\n";
        let netlist = with_sources(
            deck,
            None,
            &[(
                "local.inc",
                ".param child={3^2} fixed={agauss(10,1,1)}\n.options rspice_source=ltspice rspice_statistics=nominal rspice_exp_repeat=ltspice\n",
            )],
        );
        assert_eq!(netlist.params.get("before"), Some(9.0));
        assert_eq!(netlist.params.get("after"), Some(9.0));
        assert_eq!(netlist.params.get("child"), Some(0.0));
        assert_eq!(netlist.params.get("fixed"), Some(10.0));
        assert_eq!(netlist.options.source_simulator, None);
        assert_eq!(
            netlist.params.exp_train_dialect(),
            crate::netlist::ExpTrainDialect::Qspice
        );
        assert_eq!(
            netlist.params.statistical_mode(),
            StatisticalParamMode::Sample
        );
    }

    #[test]
    fn mixed_behavioral_sources_keep_local_operators_without_rewriting_probes() {
        let deck = "title\n.inc local.inc\n.end\n";
        let netlist = with_sources(
            deck,
            None,
            &[(
                "local.inc",
                "B1 a 0 V={log(100)+(3^2)}\nB2 b 0 I={log(100)+V(a)}\n.options rspice_dialect=xyce\n",
            )],
        );
        let ElementKind::BehavioralVoltage { expression, .. } = &netlist.elements[0].kind else {
            panic!("missing behavioral voltage");
        };
        assert_eq!(eval_expression(expression, &netlist.params).unwrap(), 2.0);
        let ElementKind::BehavioralCurrent { expression, .. } = &netlist.elements[1].kind else {
            panic!("missing behavioral current");
        };
        let upper = expression.to_ascii_uppercase();
        assert!(
            upper.contains("LOG10") && upper.contains("V(A)"),
            "{expression}"
        );
    }

    #[test]
    fn qspice_power_rules_follow_the_declaring_file_in_both_directions() {
        use crate::netlist::expr::prepare_behavioral_expression;
        for (root, child, local, inside, restored) in [
            ("rspice", "qspice", 8.0, 4.0, -4.0),
            ("ngspice", "qspice", 8.0, 4.0, -4.0),
            ("xyce", "qspice", 8.0, 4.0, -4.0),
            ("ltspice", "qspice", 8.0, 4.0, 4.0),
            ("qspice", "ngspice", -8.0, -4.0, 4.0),
            ("qspice", "rspice", -8.0, -4.0, 4.0),
            ("qspice", "xyce", 0.0, -4.0, 4.0),
            ("qspice", "ltspice", 8.0, 4.0, 4.0),
        ] {
            let deck = format!(
                "title\n.options rspice_dialect={root}\n.inc local.inc\n.param outside={{-2**2}}\n.end\n"
            );
            let source = format!(
                ".options rspice_dialect={child}\n.param inside={{-2**2}}\nB1 out 0 V={{pwr(V(in),2)+(-V(in)**2)}}\n"
            );
            let netlist = with_sources(&deck, None, &[("local.inc", &source)]);
            assert_eq!(netlist.params.get("outside"), Some(restored));
            assert_eq!(netlist.params.get("inside"), Some(inside));
            let ElementKind::BehavioralVoltage { expression, .. } = &netlist.elements[0].kind
            else {
                panic!("missing behavioral source");
            };
            let prepared = prepare_behavioral_expression(expression, &netlist.params).unwrap();
            let ast = crate::expr::parse_expression_strict(&prepared).unwrap();
            let program = crate::expr::compile(&ast);
            let mut point = crate::expr::Context::dc(&[-2.0], &[]);
            point.expression_dialect = netlist.params.expression_dialect();
            assert_eq!(
                crate::expr::Vm::new().execute(&program, &point),
                local,
                "{root}/{child}: {prepared}"
            );
        }
    }

    #[test]
    fn functions_keep_the_reading_of_their_source() {
        let deck =
            "title\n.inc functions.inc\n.param a={decimal(100)} b={decimal(log(100))}\n.end\n";
        let netlist = with_sources(
            deck,
            None,
            &[(
                "functions.inc",
                ".func decimal(x) {log(x)}\n.options rspice_dialect=xyce\n",
            )],
        );
        assert_eq!(netlist.params.get("a"), Some(2.0));
        assert!((netlist.params.get("b").unwrap() - 100f64.ln().log10()).abs() < 1e-14);
    }

    #[test]
    fn subcircuit_defaults_and_body_use_definition_but_actuals_use_call_site() {
        let deck = "title\n.inc cells.inc\n.subckt native a b r={log(100)}\nR1 a b {r}\n.ends\nX1 p 0 local\nX2 q 0 local r={log(100)}\n.end\n";
        let netlist = with_sources(
            deck,
            None,
            &[(
                "cells.inc",
                ".options rspice_dialect=xyce\n.subckt local a b r={log(100)}\n.param gain={log(100)}\nR1 a b {r*gain}\n.ends\nX3 n 0 native r={log(100)}\nX4 m 0 native\n",
            )],
        );
        let flat = crate::netlist::flatten_netlist(&netlist).unwrap();
        let mut resistances: Vec<_> = flat
            .iter()
            .filter_map(|e| match e.kind {
                ElementKind::Resistor { value, .. } => Some(value),
                _ => None,
            })
            .collect();
        resistances.sort_by(f64::total_cmp);
        assert_eq!(resistances, [2.0, 4.0, 100f64.ln(), 2.0 * 100f64.ln()]);
    }

    #[test]
    fn extrema_bind_to_each_measurement_source() {
        let netlist = with_sources(
            "title\n.inc x.inc\n.meas dc parent max v(1) to=1.5\n.end\n",
            None,
            &[(
                "x.inc",
                ".meas dc child max v(1) to=1.5\n.options rspice_dialect=xyce\n",
            )],
        );
        assert_eq!(netlist.measurements.len(), 2);
        assert!(!netlist.measurements[0].interpolate_extrema_window_ends);
        assert!(netlist.measurements[1].interpolate_extrema_window_ends);
    }

    #[test]
    fn dialect_of_a_repeated_include_depends_on_its_parent() {
        let deck = "title\n.inc local.inc\n.inc shared.inc\n.options rspice_dialect=xyce\n.end\n";
        let netlist = with_sources(
            deck,
            None,
            &[
                (
                    "local.inc",
                    ".options rspice_dialect=rspice\n.inc shared.inc\n",
                ),
                (
                    "shared.inc",
                    ".if (log(100)>3)\n.param native_read=1\n.else\n.param xyce_read=1\n.endif\n",
                ),
            ],
        );
        assert_eq!(netlist.params.get("native_read"), Some(1.0));
        assert_eq!(netlist.params.get("xyce_read"), Some(1.0));
    }
}
