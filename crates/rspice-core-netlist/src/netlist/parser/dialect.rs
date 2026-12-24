//! A source declares its reading before includes or even inline comments are
//! interpreted. Scan only literal, unconditional .OPTIONS assignments in the
//! selected source. Never derive a parent's reading from the expanded text.
use super::*;
use crate::config::SpiceDialect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Declaration {
    pub(crate) dialect: SpiceDialect,
    pub(crate) line: usize,
}

pub(crate) fn expression_dialect(dialect: SpiceDialect) -> ExpressionDialect {
    match dialect {
        SpiceDialect::Xyce => ExpressionDialect::Xyce,
        SpiceDialect::BestAvailable | SpiceDialect::Ngspice => ExpressionDialect::Ngspice,
    }
}

fn name(dialect: SpiceDialect) -> &'static str {
    match dialect {
        SpiceDialect::BestAvailable => "rspice",
        SpiceDialect::Xyce => "xyce",
        SpiceDialect::Ngspice => "ngspice",
    }
}

/// A byte search keeps the normal case free of additional tokenization.
pub(crate) fn may_declare(input: &str) -> bool {
    input.match_indices('_').any(|(i, _)| {
        i >= 6
            && input
                .as_bytes()
                .get(i - 6..i + 8)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"rspice_dialect"))
    })
}

pub(crate) fn declaration(
    lines: &[&str],
    body_start: usize,
    abort: &dyn AbortSignal,
) -> Result<Option<Declaration>, ParseWithAbortError> {
    let mut declared = None::<Declaration>;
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
        |head| head.starts_with('.'),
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
            if head.eq_ignore_ascii_case(".end") && conditional_depth == 0 {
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
                let (key, _) = expect_option_key(&mut stream, line)?;
                let has_equals = stream.consume(&TokenKind::Equals);
                if !has_equals && option_package_key_is_known(&key.to_ascii_uppercase()) {
                    // RSPICE_DIALECT is a global option only.
                    break;
                }
                if !key.eq_ignore_ascii_case("RSPICE_DIALECT") {
                    if has_equals && !stream.is_eof() {
                        stream.advance();
                    }
                    continue;
                }
                if conditional_depth != 0 {
                    return Err(ParseError::Syntax {
                        line,
                        message: "RSPICE_DIALECT cannot be conditional. Declare it outside .IF"
                            .into(),
                    });
                }
                let TokenKind::Ident(value) = &stream.peek().kind else {
                    break; // The ordinary option reader reports an invalid value.
                };
                let Some(dialect) = spice_dialect_named(value) else {
                    break;
                };
                if dialect == SpiceDialect::Xyce && xyce_physical_line_is_comment(lines[line - 1]) {
                    return Err(ParseError::Syntax { line, message:
                        "An indented RSPICE_DIALECT=XYCE would be a comment. Start .OPTIONS in column one".into() });
                }
                if let Some(first) = declared {
                    if first.dialect != dialect {
                        return Err(ParseError::Syntax {
                            line,
                            message: format!(
                                "RSPICE_DIALECT={} conflicts with {} on line {}",
                                name(dialect),
                                name(first.dialect),
                                first.line
                            ),
                        });
                    }
                } else {
                    declared = Some(Declaration { dialect, line });
                }
                stream.advance();
            }
            Ok(())
        },
    )?;
    Ok(declared)
}

pub(super) fn resolve(
    input: &str,
    lines: &[&str],
    body_start: usize,
    schedule: Option<&SourceEventSchedule>,
    options: &mut NetlistParseOptions,
    abort: &dyn AbortSignal,
) -> Result<Option<ParseDiagnostic>, ParseWithAbortError> {
    let (declared, path) = match schedule {
        Some(schedule) => match schedule.events.get(&0).and_then(|events| events.first()) {
            Some(ExpandedSourceItem::EnterSource { path, declaration }) => {
                (*declaration, Some(path))
            }
            _ => (None, None),
        },
        None if may_declare(input) => (declaration(lines, body_start, abort)?, None),
        None => (None, None),
    };
    let mut warning = None;
    if let Some(declared) = declared {
        if let Some(explicit) = options.spice_dialect
            && explicit != declared.dialect
        {
            let origin = path.map_or_else(
                || NetlistSourceLocation::in_memory(declared.line),
                |path| NetlistSourceLocation::in_file(path, declared.line),
            );
            warning = Some(ParseDiagnostic::warning_at(
                origin,
                "spice-dialect-overridden",
                format!(
                    "Caller override --spice-dialect {} takes precedence over RSPICE_DIALECT={}",
                    name(explicit),
                    name(declared.dialect)
                ),
            ));
        }
        options.spice_dialect.get_or_insert(declared.dialect);
    }
    if let Some(dialect) = options.spice_dialect {
        options.expression_dialect = expression_dialect(dialect);
    }
    Ok(warning)
}

/// Settings that apply to all source readings independently of declaration
/// precedence. An explicit statistical policy also outranks the Xyce default.
#[derive(Debug, Default)]
pub(super) struct Defaults {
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
    _suffixes: crate::spice_number::SuffixReading,
}

impl Scope {
    pub(super) fn enter(state: &mut ParseState, declaration: Declaration) -> Self {
        let parent = Reading {
            dialect: state.spice_dialect,
            expressions: state.params.expression_dialect(),
        };
        let dialect = declaration.dialect;
        Reading {
            dialect,
            expressions: expression_dialect(dialect),
        }
        .install(state);
        let _suffixes =
            crate::spice_number::read_suffixes_as_ngspice(dialect == SpiceDialect::Ngspice);
        Self { parent, _suffixes }
    }

    pub(super) fn leave(self, state: &mut ParseState) {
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
            assert_eq!(warning.line, 4);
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
    fn ltspice_source_selects_operators_before_the_first_expression() {
        let deck = "title\n.param a={3^2}\n.options rspice_source=ltspice\n.end\n";
        for path in [false, true] {
            let netlist = parse(deck, None, path);
            assert_eq!(netlist.params.get("a"), Some(0.0));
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
