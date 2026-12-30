//! Parse active source cards and enforce their lexical boundaries.
use super::*;

pub(super) fn parse(
    lines: &[&str],
    body_start: usize,
    scans: &root_scans::RootScans,
    options: &NetlistParseOptions,
    mut source_schedule: Option<SourceEventSchedule>,
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<Option<NetlistSourceLocation>, ParseWithAbortError> {
    let mut line_num = body_start;
    let mut continuation = String::new();
    let mut continuation_line = None;
    let mut continuation_origin = None;
    let mut data_table: Option<DataTableBuilder> = None;
    // Where the open `.DATA` table and `.CONNECTRULES` card were written,
    // for a refusal about either as a whole.
    let mut data_opened: Option<Written> = None;
    let mut connect_rules_opened: Option<Written> = None;
    let mut active_sources = Vec::new();
    let mut deferred_source_boundaries = Vec::new();
    let mut termination = None;
    let mut root_eof = None;
    // The line a Verilog-A source directive was taken from, in the file that
    // wrote it, while it is still the line immediately before. A directive
    // is consumed whole and leaves no card open, so a `+` line here
    // continues nothing.
    let mut veriloga_directive_line: Option<usize> = None;
    // The `.CONNECTRULES` card being read. Its lines are Verilog-AMS text, so
    // they are taken before SPICE comment stripping reaches them; `None`
    // inside the card means a card a false `.IF` branch switched off.
    let mut connect_rules: Option<Option<crate::netlist::connect_rules::ConnectRulesCard>> = None;
    let mut shell_continuation = false;
    state.forward_parameters = super::forward_params::ForwardParameters::new(
        std::sync::Arc::clone(&scans.forward_parameter_names),
    );
    state.urc_lines =
        super::urc::UrcLines::new(std::sync::Arc::clone(&scans.forward_parameter_names));
    // Any line that starts with a letter may be an element card. Sizing the
    // element column and the maps keyed by element for them up front spares a
    // large flat deck their repeated regrowth, each of which moved or rehashed
    // every element read so far.
    let element_cards = scans.element_cards;
    state.elements.reserve(element_cards);
    state.element_origins.reserve(element_cards);
    state.element_names.reserve(element_cards);

    process_source_events_at(
        source_schedule.as_mut(),
        0,
        &mut active_sources,
        &mut deferred_source_boundaries,
        &mut continuation,
        &mut continuation_line,
        &mut continuation_origin,
        state,
        abort,
    )?;

    for (zero_based_line, line) in lines.iter().enumerate().skip(body_start) {
        process_source_events_at(
            source_schedule.as_mut(),
            zero_based_line,
            &mut active_sources,
            &mut deferred_source_boundaries,
            &mut continuation,
            &mut continuation_line,
            &mut continuation_origin,
            state,
            abort,
        )?;
        poll_parse_abort(abort, zero_based_line)?;
        poll_parse_text(abort, line)?;
        line_num += 1;
        let origin = source_schedule
            .as_ref()
            .and_then(|schedule| schedule.origin(zero_based_line))
            .cloned()
            .unwrap_or_else(|| NetlistSourceLocation::in_memory(line_num));
        // `line_num` counts the lines of the text read, an include's lines
        // standing for its card; a refusal names the line of the file that
        // wrote this one.
        let included = active_sources.len() > 1;
        let here = |error: ParseError| {
            ParseWithAbortError::from(source_map_logical_line_error(
                error, line_num, &origin, included,
            ))
        };

        let xyce_syntax = source_schedule
            .as_ref()
            .and_then(|schedule| schedule.physical_syntax.last())
            .copied()
            .unwrap_or(options.expression_dialect)
            == ExpressionDialect::Xyce;
        let allow_non_semicolon_comments = !xyce_syntax;
        if xyce_syntax && xyce_physical_line_is_comment(line) {
            continue;
        }

        if connect_rules.is_some() {
            let raw = line.trim_start();
            if let Some(text) = raw.strip_prefix('+') {
                if let Some(Some(card)) = connect_rules.as_mut()
                    && let Err(message) = card.continue_with(text, origin.clone())
                {
                    let refusal = here(ParseError::Syntax {
                        line: line_num,
                        message,
                    });
                    state.read_past("", &origin, false, refusal)?;
                    connect_rules = Some(None);
                }
                continue;
            }
            if !raw.is_empty()
                && !raw.starts_with('*')
                && let Err(error) =
                    close_connect_rules(connect_rules.take(), connect_rules_opened.take(), state)
            {
                state.read_past("", &origin, false, error)?;
            }
        }

        // Strip inline comments (common SPICE syntax), then trim.
        // We intentionally keep this simple and treat these markers as comment
        // starts only when they appear outside quoted strings.
        let no_inline_comment = strip_inline_semicolon_comment_with_non_semicolon_comments(
            line,
            allow_non_semicolon_comments,
        );
        let trimmed = no_inline_comment.trim();
        // ngspice's shell-style `\\` at the end of a card makes the next line
        // its continuation.
        let shell_continued = std::mem::take(&mut shell_continuation);
        let trimmed = match trimmed.strip_suffix("\\\\") {
            Some(head) if !xyce_syntax && !trimmed.starts_with('*') => {
                shell_continuation = true;
                head.trim_end()
            }
            _ => trimmed,
        };
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        let shell_joined;
        let trimmed = if shell_continued && !trimmed.starts_with('+') {
            shell_joined = format!("+{trimmed}");
            shell_joined.as_str()
        } else {
            trimmed
        };

        let ordinary_continuation = data_table.is_none() && trimmed.starts_with('+');
        if !ordinary_continuation {
            flush_pending_logical_line(
                &mut continuation,
                &mut continuation_line,
                &mut continuation_origin,
                state,
                active_sources.len() > 1,
                abort,
            )?;
            apply_deferred_source_boundaries(
                &mut deferred_source_boundaries,
                false,
                &mut active_sources,
                state,
            )?;
        }

        let head = trimmed.split_whitespace().next().unwrap_or("");
        if data_table.is_none() && state.passes_over_data_row(trimmed) {
            continue;
        }
        if let Some(table) = data_table.as_mut() {
            // A refusal names this line, or the `.DATA` line it opened on.
            let in_table = |error: ParseWithAbortError| match error {
                ParseWithAbortError::Parse(ParseError::Syntax { line, message })
                    if line != line_num =>
                {
                    let error = ParseError::Syntax { line, message };
                    match &data_opened {
                        Some(opened) => opened.locate(error),
                        None => error.into(),
                    }
                }
                ParseWithAbortError::Parse(error) => here(error),
                aborted => aborted,
            };
            // A table refused at its end is closed; one refused at a row is
            // passed over to its end, and one with no end, or another table
            // in it, leaves what follows unknown.
            let (closes, refused_as, refusal) = if head.eq_ignore_ascii_case(".enddata") {
                let finished = data_table
                    .take()
                    .expect(".DATA builder exists while inside data block")
                    .finish(line_num, abort);
                match finished {
                    Ok(table) => {
                        state.data_tables.push(table);
                        (true, "", None)
                    }
                    Err(error) => (true, "", Some(in_table(error))),
                }
            } else if head.eq_ignore_ascii_case(".data") {
                let error = here(ParseError::Syntax {
                    line: line_num,
                    message: ".DATA cannot be nested inside another .DATA block".to_string(),
                });
                (true, ".enddata", Some(error))
            } else if is_dot_command_head(head) {
                let error = ParseError::Syntax {
                    line: table.opened_at_line,
                    message: ".DATA without a matching .ENDDATA".to_string(),
                };
                (true, ".enddata", Some(in_table(error.into())))
            } else {
                match table.push_line(line_num, trimmed, &state.params, abort) {
                    Ok(()) => (false, "", None),
                    Err(error) => (true, ".data", Some(in_table(error))),
                }
            };
            if closes {
                data_table = None;
                data_opened = None;
            }
            if let Some(refusal) = refusal {
                state.read_past(refused_as, &origin, false, refusal)?;
            }
            continue;
        }

        // Handle line continuation (+ at start of line)
        if let Some(rest) = trimmed.strip_prefix('+') {
            // A Verilog-A source directive is taken whole and closes no card,
            // so the continuation machinery has nothing to attach this to: it
            // would open a fresh logical line whose first character is the
            // continuation's own text, and the deck would silently gain a card
            // the author never wrote.
            if let Some(directive_line) = veriloga_directive_line {
                let refusal = here(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "continuation line has nothing to continue: the Verilog-A source \
                         directive on line {directive_line} takes no '+' continuation"
                    ),
                });
                state.read_past("", &origin, false, refusal)?;
                continue;
            }
            // Before any card, ngspice drops a continuation line with a
            // message rather than read its text as a card of its own.
            if continuation.is_empty() && !xyce_syntax {
                let message = format!(
                    "continuation line {} follows no card and is ignored",
                    origin.line
                );
                state.diagnostics.push(ParseDiagnostic::warning_at(
                    origin,
                    "orphan-continuation",
                    message,
                ));
                continue;
            }
            continuation_line.get_or_insert(line_num);
            continuation_origin.get_or_insert_with(|| origin.clone());
            continuation.push(' ');
            continuation.push_str(rest);
            continue;
        }
        veriloga_directive_line = None;

        // Check for .END
        if trimmed.eq_ignore_ascii_case(".end") {
            termination = Some((MissingSubcircuitEndsBoundary::EndCard, origin));
            break;
        }

        // `.ALTER` ends the base deck; the variants expand textually
        // before parsing (multi-run), so this parse stops here.
        if head.eq_ignore_ascii_case(".alter") {
            log::info!(
                "line {line_num}: .ALTER present; this parse covers the base deck - \
                 run multi-run expansion for the alter variants"
            );
            termination = Some((MissingSubcircuitEndsBoundary::AlterCard, origin));
            break;
        }
        // The cards below are taken as their first line is read, except in a
        // branch each instance decides, where a card about the whole deck is
        // collected like any other and then left to the instances.
        let own_reading = state.whole_deck_card_refusal(head, line_num).is_none();
        // DATA cards are consumed here rather than by process_line_gated.
        // Inactive cards use ordinary logical-line collection so '+' text
        // stays attached to its card and cannot invent a conditional directive.
        if own_reading && head.eq_ignore_ascii_case(".data") && !state.conditionals_suppress() {
            match DataTableBuilder::new(line_num, trimmed, options.resource_limits, abort) {
                Ok(table) => data_table = Some(table),
                Err(ParseWithAbortError::Parse(error)) => {
                    state.read_past(trimmed, &origin, false, here(error))?;
                    continue;
                }
                Err(aborted) => return Err(aborted),
            }
            data_opened = Some(Written {
                expanded: line_num,
                origin: origin.clone(),
                included,
            });
            continue;
        }
        // Xyce ignores a `.ENDDATA` that no `.DATA` opened, since it never
        // needs one to close a table (N_IO_CircuitBlock.C:1554); ngspice
        // refuses the card ("unimplemented dot command"), and so do the
        // other dialects.
        if own_reading && head.eq_ignore_ascii_case(".enddata") && !state.conditionals_suppress() {
            if xyce_syntax {
                continue;
            }
            let refusal = here(ParseError::Syntax {
                line: line_num,
                message: ".ENDDATA without matching .DATA".to_string(),
            });
            state.read_past("", &origin, false, refusal)?;
            continue;
        }

        if own_reading && head.eq_ignore_ascii_case(".connectrules") {
            if state.conditionals_suppress() {
                connect_rules = Some(None);
                continue;
            }
            let opened = if let Some(frame) = state.open_subcircuit() {
                Err(format!(
                    ".CONNECTRULES is a deck-level card; it cannot be written inside \
                     subcircuit '{}'",
                    frame.qualified_name
                ))
            } else {
                crate::netlist::connect_rules::ConnectRulesCard::open(
                    line,
                    line_num,
                    origin.clone(),
                )
            };
            let card = match opened {
                Ok(card) => card,
                Err(message) => {
                    let refusal = here(ParseError::Syntax {
                        line: line_num,
                        message,
                    });
                    state.read_past("", &origin, false, refusal)?;
                    connect_rules = Some(None);
                    continue;
                }
            };
            connect_rules = Some(Some(card));
            connect_rules_opened = Some(Written {
                expanded: line_num,
                origin,
                included,
            });
            continue;
        }

        // Handle a Verilog-A source directive directly, in any of its
        // spellings, before continuation handling.
        if own_reading && is_veriloga_source_command(head) {
            // The directive is taken here rather than through `process_line`,
            // so the conditional stack has to be honoured explicitly. A card
            // inside a false `.IF` branch does not exist, and a source
            // directive is no different: collecting it would bind masters the
            // deck deliberately switched off, and an instance beside it would
            // resolve against a module the author excluded.
            if state.conditionals_suppress() {
                veriloga_directive_line = Some(origin.line);
                continue;
            }
            let Some(mut include) = parse_veriloga_directive(trimmed) else {
                let refusal = here(ParseError::Syntax {
                    line: line_num,
                    message: "Invalid Verilog-A include; expected .VERILOGA filename [MODELNAME] [module=MODULE] [incdir=PATH]... [undef=NAME]... [define=NAME[=VALUE]]... with closed quotes and no extra fields".to_owned(),
                });
                state.read_past("", &origin, false, refusal)?;
                veriloga_directive_line = Some(origin.line);
                continue;
            };
            // A Verilog-A source names a global instance master, the way
            // Spectre's `ahdl_include` does, so writing one inside a
            // `.SUBCKT` body does not scope it to that subcircuit. Keep the
            // global scope — a deck that relies on it still works — and say
            // once, naming the subcircuit, that the scope is not what the
            // placement suggests.
            let enclosing_subcircuit = state
                .open_subcircuit()
                .map(|frame| frame.qualified_name.clone());
            if let Some(subcircuit) = enclosing_subcircuit {
                state.diagnostics.push(ParseDiagnostic::warning_at(
                    origin.clone(),
                    "veriloga-directive-hoisted",
                    format!(
                        "Verilog-A source directive inside subcircuit '{subcircuit}' at line \
                         {} is hoisted to the top level; the master it defines is \
                         visible to the whole deck",
                        origin.line
                    ),
                ));
            }
            // The file that wrote the directive owns the directory a relative
            // source path resolves against, exactly as it does for `.include`.
            include.origin = origin.clone();
            log::debug!("Found .VERILOGA include: {:?}", include.file_path);
            state.push_veriloga_include(include);
            veriloga_directive_line = Some(origin.line);
            continue; // Skip normal processing
        }

        // Start new continuation or process line, reusing the buffer.
        continuation.clear();
        continuation.push_str(trimmed);
        continuation_line = Some(line_num);
        continuation_origin = Some(origin);
    }

    if termination.is_none() {
        process_source_events_at(
            source_schedule.as_mut(),
            lines.len(),
            &mut active_sources,
            &mut deferred_source_boundaries,
            &mut continuation,
            &mut continuation_line,
            &mut continuation_origin,
            state,
            abort,
        )?;
    }

    close_connect_rules(connect_rules.take(), connect_rules_opened.take(), state)?;

    if let Some(table) = data_table {
        let error = ParseError::Syntax {
            line: table.opened_at_line,
            message: ".DATA without a matching .ENDDATA".to_string(),
        };
        return Err(match &data_opened {
            Some(opened) => opened.locate(error),
            None => error.into(),
        });
    }

    // Process final line
    if !continuation.is_empty() {
        flush_pending_logical_line(
            &mut continuation,
            &mut continuation_line,
            &mut continuation_origin,
            state,
            active_sources.len() > 1,
            abort,
        )?;
    }
    if termination.is_none() {
        root_eof = apply_deferred_source_boundaries(
            &mut deferred_source_boundaries,
            true,
            &mut active_sources,
            state,
        )?;
    }

    if let Some(frame) = state.conditional_stack.last() {
        return Err(source_map_logical_line_error(
            ParseError::Syntax {
                line: frame.opened_at_line,
                message: ".if without a matching .endif".to_string(),
            },
            frame.opened_at_line,
            &frame.opened_at,
            frame.opened_in_include,
        )
        .into());
    }

    if let Some((boundary, detected_at)) = termination {
        if let Some(error) = state.missing_subcircuit_ends(detected_at, boundary) {
            return Err(error.into());
        }
    } else {
        let detected_at = root_eof
            .clone()
            .unwrap_or_else(|| NetlistSourceLocation::in_memory(lines.len() + 1));
        if let Some(error) = state.missing_subcircuit_ends(
            detected_at.clone(),
            MissingSubcircuitEndsBoundary::EndOfSource,
        ) {
            return Err(error.into());
        }
    }
    match super::forward_params::read_postponed_elements(state, abort) {
        // The value they waited for can be a refused card's.
        Err(ParseWithAbortError::Parse(_)) if state.has_refused_cards() => {}
        read => read?,
    }

    Ok(root_eof)
}

/// Where a card the body reads over several lines was written: its line in
/// the text read, the file and line that wrote it, and whether that file is
/// an include.
struct Written {
    expanded: usize,
    origin: NetlistSourceLocation,
    included: bool,
}

impl Written {
    /// `error`, a refusal of the card as a whole, on the line of the file
    /// that wrote the card.
    fn locate(&self, error: ParseError) -> ParseWithAbortError {
        source_map_logical_line_error(error, self.expanded, &self.origin, self.included).into()
    }
}

/// Close a `.CONNECTRULES` card, written where `opened` says: a block is
/// named once in a deck.
fn close_connect_rules(
    card: Option<Option<crate::netlist::connect_rules::ConnectRulesCard>>,
    opened: Option<Written>,
    state: &mut ParseState,
) -> Result<(), ParseWithAbortError> {
    let Some(Some(card)) = card else {
        return Ok(());
    };
    let line = card.line();
    let locate = |error: ParseError| match &opened {
        Some(opened) => opened.locate(error),
        None => error.into(),
    };
    let block = card
        .finish()
        .map_err(|message| locate(ParseError::Syntax { line, message }))?;
    if let Some(first) = state
        .connect_rules
        .iter()
        .find(|existing| existing.name == block.name)
    {
        return Err(locate(ParseError::Syntax {
            line,
            message: format!(
                ".CONNECTRULES {} is already written at {}; a block is named once",
                block.name, first.origin
            ),
        }));
    }
    state.connect_rules.push(block);
    Ok(())
}
