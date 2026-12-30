//! Structured diagnostics for the netlist editor: the lints and parser
//! adapters that produce the canonical records in
//! [`crate::state::netlist_diagnostics`].

use std::ops::Range;

use rspice_core::netlist::{
    DeckIndex, DeckIndexSource, DeckSymbolKind, NetlistDefinition, NetlistReference, ReferenceKind,
    SourceKind,
};
use rspice_model_library::lookup::{DefinitionKind, ModelLookup};

use crate::state::netlist_diagnostics::{
    Diagnostic, DiagnosticFix, NetlistDiagnosticCollection, line_column_for_span,
};
use crate::workbench::text_editor::virtual_text_editor::SourceMark;
use crate::workbench::{MessageCatalog, MessageId};

/// Severity levels shown by the gutter, strip, and syntax highlighter: the
/// shared source-diagnostic severity, so an editor finding and a compiler
/// service finding rank and serialize alike.
pub use rspice_vocabulary::diagnostics::DiagnosticSeverity;

/// Put the findings of a check of the shown text in the reader's terms.
///
/// A finding about the text itself (it has a line in it) names the file the
/// reader sees, `shown`, rather than whatever name the check read the text
/// under: an unnamed buffer is checked as a made-up file, and that name means
/// nothing to anyone. With no file to name it names none. A parser complaint
/// of the shape "Expected node name, found Eof" says instead what is missing
/// on which card: "'R1' is missing a node name.".
pub(super) fn as_the_reader_sees_them(
    diagnostics: &mut [Diagnostic],
    buffer: &str,
    shown: Option<&std::path::Path>,
    messages: MessageCatalog,
) {
    let lines = buffer.lines().collect::<Vec<_>>();
    for diagnostic in diagnostics {
        let Some(line) = diagnostic.line else {
            continue;
        };
        diagnostic.source_path = shown.map(std::path::Path::to_path_buf);
        diagnostic.refresh_canonical_location();
        if let Some(message) = expected_found_in_words(&diagnostic.message, &lines, line, messages)
        {
            diagnostic.message = message;
        }
    }
}

/// `finding` about `line` of `text`, counted from 1, as the editor's own
/// finding there reads: see [`as_the_reader_sees_them`]. `None` when it says
/// what is wrong in words already.
pub(crate) fn finding_in_words(
    finding: &str,
    text: &str,
    line: usize,
    messages: MessageCatalog,
) -> Option<String> {
    let lines = text.lines().collect::<Vec<_>>();
    expected_found_in_words(finding, &lines, line.checked_sub(1)?, messages)
}

/// One finding as the editor marks it: the stretch of its line it is about,
/// the same stretch as bytes of the text, and what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProblemMark {
    pub(crate) mark: SourceMark,
    pub(crate) bytes: Range<usize>,
    pub(crate) severity: DiagnosticSeverity,
    pub(crate) message: String,
}

/// The current findings of the shown text, each marked under the stretch of
/// its line it is about: the bytes the finding names, else the word at the
/// column it names, else the first word of the card on its line, which is the
/// card a finding about the whole card is about. In source order.
pub(super) fn problem_marks(
    diagnostics: &NetlistDiagnosticCollection,
    buffer: &crate::state::RevisedText,
    revision: u64,
) -> Vec<ProblemMark> {
    // The text is read in one piece, and where its lines start, only once a
    // current finding names a line: the findings of a text the editor has
    // moved past name none of its lines, and a deck's every keystroke moves
    // past them.
    let line_starts = std::cell::OnceCell::new();
    let line_text = |line: usize| {
        let buffer = buffer.as_str();
        let line_starts = line_starts.get_or_init(|| {
            std::iter::once(0)
                .chain(buffer.match_indices('\n').map(|(at, _)| at + 1))
                .collect::<Vec<_>>()
        });
        let start = *line_starts.get(line)?;
        let end = line_starts
            .get(line + 1)
            .map_or(buffer.len(), |next| next - 1);
        let text = buffer.get(start..end)?;
        Some((start, text.strip_suffix('\r').unwrap_or(text)))
    };
    let mut marks = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.is_current() && diagnostic.canonical.revision == revision)
        .filter_map(|diagnostic| {
            let line = diagnostic.line?;
            let (start, text) = line_text(line)?;
            let bytes = match (&diagnostic.span, diagnostic.column) {
                (Some(span), _) if span.start >= start && span.start <= start + text.len() => {
                    span.start - start..span.end.clamp(span.start, start + text.len()) - start
                }
                (_, Some(column)) => word_at(text, column),
                _ => card_word(text),
            };
            let message = diagnostic.message.clone();
            Some(marked(
                line,
                (start, text),
                bytes,
                diagnostic.severity,
                message,
            ))
        })
        .collect::<Vec<_>>();
    marks.sort_by_key(|mark| (mark.bytes.start, mark.bytes.end));
    marks
}

/// A finding on `bytes` of `text`, the zero-based `line`, which starts at the
/// byte `start` of the document.
fn marked(
    line: usize,
    (start, text): (usize, &str),
    bytes: Range<usize>,
    severity: DiagnosticSeverity,
    message: String,
) -> ProblemMark {
    let column_of = |byte: usize| text.get(..byte).map_or(0, |head| head.chars().count());
    ProblemMark {
        mark: SourceMark {
            line,
            columns: column_of(bytes.start)..column_of(bytes.end),
            severity,
        },
        bytes: start + bytes.start..start + bytes.end,
        severity,
        message,
    }
}

/// The error `message` on the card at the zero-based `line` of `text`; `None`
/// where the line no longer reads as it did, `was`, when that is given.
pub(super) fn card_mark(
    text: &str,
    line: usize,
    was: Option<&str>,
    message: &str,
) -> Option<ProblemMark> {
    let start = match line.checked_sub(1) {
        None => 0,
        Some(before) => text.match_indices('\n').nth(before)?.0 + 1,
    };
    let card = text[start..].lines().next()?;
    was.is_none_or(|was| was == card).then(|| {
        let severity = DiagnosticSeverity::Error;
        marked(
            line,
            (start, card),
            card_word(card),
            severity,
            message.to_owned(),
        )
    })
}

/// Whether `character` separates two words of a card.
fn separates_words(character: char) -> bool {
    character.is_whitespace() || matches!(character, '=' | '(' | ')' | ',')
}

/// The word of `text` at byte `column`; at a separator or past the end, the
/// empty stretch there.
fn word_at(text: &str, column: usize) -> Range<usize> {
    let column = column.min(text.len());
    if !text.is_char_boundary(column) {
        return column..column;
    }
    let start = text[..column]
        .char_indices()
        .rev()
        .find(|(_, character)| separates_words(*character))
        .map_or(0, |(at, character)| at + character.len_utf8());
    let end = text[column..]
        .find(separates_words)
        .map_or(text.len(), |at| column + at);
    start..end.max(start)
}

/// The first word of the card on `text`: its name, or on a `+` line the first
/// word after the `+`.
fn card_word(text: &str) -> Range<usize> {
    let mut lead = text.len() - text.trim_start().len();
    if let Some(rest) = text[lead..].strip_prefix('+') {
        lead = text.len() - rest.trim_start().len();
    }
    let end = text[lead..]
        .find(char::is_whitespace)
        .map_or(text.len(), |at| lead + at);
    lead..end
}

/// "Expected node name, found Eof" on `line` (zero-based), in words: what the
/// card is missing, or what is written where the parser wanted something else.
fn expected_found_in_words(
    message: &str,
    lines: &[&str],
    line: usize,
    messages: MessageCatalog,
) -> Option<String> {
    let rest = message.strip_prefix("Expected ")?;
    let (expected, found) = rest.split_once(", found ")?;
    if expected.is_empty() || found.contains('\n') {
        return None;
    }
    let card = card_head_on(lines, line)?;
    let expected = with_article(expected);
    Some(match found_in_words(found, messages) {
        None => messages.format(
            MessageId::NetlistCardMissing,
            &[("card", card), ("expected", &expected)],
        ),
        Some(found) => messages.format(
            MessageId::NetlistCardExpected,
            &[("card", card), ("expected", &expected), ("found", &found)],
        ),
    })
}

/// The first word of the card written on `line`, a `+` continuation line
/// naming the card it continues.
fn card_head_on<'a>(lines: &[&'a str], line: usize) -> Option<&'a str> {
    let mut at = line.min(lines.len().checked_sub(1)?);
    while lines[at].trim_start().starts_with('+') && at > 0 {
        at -= 1;
    }
    lines[at].split_whitespace().next()
}

/// The token a parser message names, the way it is written: `None` for the
/// end of the card.
fn found_in_words(found: &str, messages: MessageCatalog) -> Option<String> {
    let quoted = |inner: &str| {
        let text = inner
            .strip_prefix('"')
            .and_then(|inner| inner.strip_suffix('"'))
            .unwrap_or(inner);
        format!("'{text}'")
    };
    let inside = |name: &str| {
        found
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('('))
            .and_then(|rest| rest.strip_suffix(')'))
    };
    Some(match found {
        "Eof" | "Newline" => return None,
        "Equals" => "'='".to_owned(),
        "Comma" => "','".to_owned(),
        "LParen" => "'('".to_owned(),
        "RParen" => "')'".to_owned(),
        "LBracket" => "'['".to_owned(),
        "RBracket" => "']'".to_owned(),
        "Plus" => "'+'".to_owned(),
        "Minus" => "'-'".to_owned(),
        "Star" => "'*'".to_owned(),
        "Slash" => "'/'".to_owned(),
        "AtSign" => "'@'".to_owned(),
        "Tilde" => "'~'".to_owned(),
        _ => {
            if let Some(name) = inside("Ident").or_else(|| inside("StringLit")) {
                quoted(name)
            } else if let Some(expression) = inside("Expression") {
                format!("{{{}}}", expression.trim_matches('"'))
            } else if found.starts_with("Number") {
                messages.text(MessageId::NetlistFoundNumber)
            } else if let Some(other) = inside("Other") {
                format!("'{}'", other.trim_matches('\''))
            } else {
                found.to_owned()
            }
        }
    })
}

/// `noun` after "a" or "an".
fn with_article(noun: &str) -> String {
    let article = if noun.starts_with(['a', 'e', 'i', 'o', 'u', 'A', 'E', 'I', 'O', 'U']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {noun}")
}

/// Carry diagnostics of a composed narrow-override deck back into the
/// override's own text.
///
/// A narrow override executes as the generated base with the override's
/// lines spliced in before the base's `.end`, so that is the deck the editor
/// parses and every line, column and byte range the parse reports is a
/// position in it. The override is what the editor shows and what a fix
/// edits, so a position taken over unchanged rewrote the wrong bytes of the
/// reader's file and decorated the wrong lines.
///
/// The splice re-terminates every line in the base's own line ending, so the
/// override's bytes are not one span of the composed deck — but each of its
/// lines is one whole line of it, the block that ends at the composed deck's
/// terminal `.end`. Positions are carried line by line. A diagnostic about
/// the generated base has no place in this text: it keeps its message, says
/// where it is, and loses its range and its fix.
pub(super) fn in_authored_text(
    diagnostics: Vec<Diagnostic>,
    composed: &str,
    authored: &str,
    messages: MessageCatalog,
) -> Vec<Diagnostic> {
    let composed_starts: Vec<usize> = std::iter::once(0)
        .chain(composed.match_indices('\n').map(|(index, _)| index + 1))
        .collect();
    // Each authored line as the splice sees it: its start, and the length of
    // its text without the line ending `str::lines` drops.
    let mut authored_lines = Vec::new();
    let mut start = 0;
    for line in authored.lines() {
        authored_lines.push((start, line.len()));
        start = authored[start..]
            .find('\n')
            .map_or(authored.len(), |newline| start + newline + 1);
    }
    let end_line = rspice_simulation::netlist_preparation::terminal_end_card_offset(composed)
        .map(|end| composed[..end].matches('\n').count());
    let first = end_line.and_then(|end| end.checked_sub(authored_lines.len()));
    let authored_line = |composed_line: usize| {
        first
            .zip(end_line)
            .filter(|(first, end)| (*first..*end).contains(&composed_line))
            .map(|(first, _)| composed_line - first)
    };
    let line_of = |offset: usize| composed_starts.partition_point(|start| *start <= offset) - 1;
    let offset_in_authored = |offset: usize| {
        let line = line_of(offset);
        let (start, length) = authored_lines[authored_line(line)?];
        Some(start + (offset - composed_starts[line]).min(length))
    };
    let range_in_authored = |range: &Range<usize>| {
        let start = offset_in_authored(range.start)?;
        let end = if range.end > range.start {
            offset_in_authored(range.end - 1)? + 1
        } else {
            start
        };
        Some(start..end.max(start))
    };

    diagnostics
        .into_iter()
        .map(|mut diagnostic| {
            let Some(line) = diagnostic
                .line
                .or_else(|| diagnostic.span.as_ref().map(|span| line_of(span.start)))
            else {
                // Not located in the root deck at all: an included source's
                // own line, or no place.
                return diagnostic;
            };
            match authored_line(line) {
                Some(own_line) => {
                    if diagnostic.source_line == diagnostic.line {
                        diagnostic.source_line = diagnostic.line.map(|_| own_line);
                    }
                    diagnostic.line = diagnostic.line.map(|_| own_line);
                    diagnostic.span = diagnostic.span.as_ref().and_then(range_in_authored);
                    diagnostic.fix = diagnostic.fix.take().and_then(|fix| {
                        range_in_authored(&fix.span).map(|span| DiagnosticFix { span, ..fix })
                    });
                }
                None => {
                    diagnostic.message = messages.format(
                        MessageId::NetlistInGeneratedNetlist,
                        &[("message", &diagnostic.message)],
                    );
                    diagnostic.line = None;
                    diagnostic.source_line = None;
                    diagnostic.column = None;
                    diagnostic.span = None;
                    diagnostic.fix = None;
                }
            }
            if diagnostic.fix.is_none() {
                // The canonical record keeps the fixes it already had when
                // there is no new one to derive, and the ones it has are
                // ranges of the composed deck.
                diagnostic.canonical.quick_fixes.clear();
            }
            diagnostic.refresh_canonical_location();
            diagnostic
        })
        .collect()
}

/// The names a deck asks for and nothing defines: what
/// [`unknown_reference_diagnostics`] finds, for a deck of `kind` that
/// `netlist` is the parse of.
///
/// A deck with Spectre in it is not SPICE from end to end. Its Spectre
/// parts are the Spectre front end's to judge, which refuses an instance of
/// a master it does not know. The names its SPICE parts ask for are found as
/// the deck's index reads them, and known by what the parse of the whole deck
/// defines, whichever part defines it.
pub(super) fn unknown_name_findings(
    buffer: &str,
    kind: SourceKind,
    netlist: &rspice_core::Netlist,
    unread: &[rspice_core::netlist::UnreadSourceRegion],
    given: Option<&ModelLookup>,
    messages: MessageCatalog,
) -> Vec<Diagnostic> {
    if kind == SourceKind::DeckRoot {
        return unknown_reference_diagnostics(buffer, Some(netlist), unread, given, messages);
    }
    if names_veriloga_source(buffer) || !netlist.veriloga_includes.is_empty() {
        return Vec::new();
    }
    let defined = DefinedElsewhere::read_by(netlist);
    let index = DeckIndex::build(&[DeckIndexSource::copied("", buffer, kind)]);
    index
        .references()
        .filter_map(|reference| {
            let kind = match reference.kind() {
                DeckSymbolKind::Model => ReferenceKind::Model,
                DeckSymbolKind::Subcircuit => ReferenceKind::Subcircuit,
                _ => return None,
            };
            let line = reference.line();
            if reference.target().is_some()
                || unread.iter().any(|region| region.lines.contains(&line))
            {
                return None;
            }
            let named = NetlistReference {
                name: reference.name().into_owned(),
                kind,
                span: reference.span(),
                scope: None,
            };
            let known = defined.defines(&named) || given.is_some_and(|given| finds(given, &named));
            (!known).then(|| unknown_reference(buffer, named, None, messages))
        })
        .collect()
}

/// One finding per model or subcircuit reference in `buffer` that no
/// definition visible to it names.
///
/// `read` is the parse of `buffer` with the files it names read. What those
/// files define, as that parse read them, is known wherever the deck names
/// it; a deck that names other files is not checked without it, since a name
/// defined in a file nothing read is never an error. `unread` is what the
/// parse of `buffer` did not read: a definition there defines nothing, and a
/// reference there is not one. `given` is where a run of `buffer` looks a
/// name up beyond its own lines, as a run of the generated netlist does in
/// the project's model files and the RSpice library: a name it finds is
/// known wherever the deck names it.
pub(super) fn unknown_reference_diagnostics(
    buffer: &str,
    read: Option<&rspice_core::Netlist>,
    unread: &[rspice_core::netlist::UnreadSourceRegion],
    given: Option<&ModelLookup>,
    messages: MessageCatalog,
) -> Vec<Diagnostic> {
    // A Verilog-A source declares masters only its compile names.
    if names_veriloga_source(buffer) {
        return Vec::new();
    }
    let elsewhere = if names_other_files(buffer) {
        match read {
            Some(netlist) => DefinedElsewhere::read_by(netlist),
            None => return Vec::new(),
        }
    } else {
        DefinedElsewhere::default()
    };

    let map = rspice_core::netlist::source_map_for_editor_as_read(buffer, unread);
    let mut diagnostics = Vec::new();

    for reference in map.references {
        if elsewhere.defines(&reference) || given.is_some_and(|given| finds(given, &reference)) {
            continue;
        }
        let definitions = match reference.kind {
            ReferenceKind::Model => &map.model_defs,
            ReferenceKind::Subcircuit => &map.subckt_defs,
        };
        let visible = visible_definitions(&reference, definitions);
        if visible
            .iter()
            .any(|definition| answers_to(reference.kind, &definition.name, &reference.name))
        {
            continue;
        }

        let nearest = nearest_definition(&reference.name, &visible);
        diagnostics.push(unknown_reference(buffer, reference, nearest, messages));
    }

    diagnostics
}

/// The finding that nothing defines the name `reference` asks for in
/// `buffer`, with the name to write instead when one is near.
fn unknown_reference(
    buffer: &str,
    reference: NetlistReference,
    replacement: Option<String>,
    messages: MessageCatalog,
) -> Diagnostic {
    let (line, column) = line_column_for_span(buffer, reference.span.start);
    let unknown = match reference.kind {
        ReferenceKind::Model => MessageId::NetlistUnknownModel,
        ReferenceKind::Subcircuit => MessageId::NetlistUnknownSubcircuit,
    };
    let fix = replacement.as_ref().map(|replacement| DiagnosticFix {
        label: messages.format(MessageId::NetlistReplaceWith, &[("name", replacement)]),
        span: reference.span.clone(),
        replacement: replacement.clone(),
        add_file: None,
    });

    let mut diagnostic = Diagnostic::current(
        "rspice.netlist.semantic",
        match reference.kind {
            ReferenceKind::Model => "SPICE-UNKNOWN-MODEL",
            ReferenceKind::Subcircuit => "SPICE-UNKNOWN-SUBCIRCUIT",
        },
        DiagnosticSeverity::Error,
        messages.format(unknown, &[("name", &reference.name)]),
    );
    diagnostic.source_line = Some(line);
    diagnostic.span = Some(reference.span);
    diagnostic.line = Some(line);
    diagnostic.column = Some(column);
    diagnostic.fix = fix;
    diagnostic.refresh_canonical_location();
    diagnostic
}

/// Canonical code for the one note a `.control` block reaches Problems as.
pub(super) const CONTROL_REGION_CODE: &str = "SPICE-CONTROL-REGION";

/// What the parse of `buffer` found to say, as the editor's findings: the
/// engine's warnings, and one note for a `.control` block.
pub(super) fn parser_diagnostics(
    netlist: &rspice_core::Netlist,
    buffer: &str,
    editor_source_path: Option<&std::path::Path>,
    messages: MessageCatalog,
) -> Vec<Diagnostic> {
    let origin_of = |line: usize,
                     origin: Option<&rspice_core::netlist::NetlistSourceLocation>|
     -> rspice_core::netlist::NetlistSourceLocation {
        origin
            .cloned()
            .unwrap_or_else(|| match &netlist.source_path {
                Some(path) => rspice_core::netlist::NetlistSourceLocation::in_file(path, line),
                None => rspice_core::netlist::NetlistSourceLocation::in_memory(line),
            })
    };
    let mut diagnostics = netlist
        .diagnostics
        .iter()
        // A `.control` command the engine ignored is told in its block's
        // one note, not as a warning of its own.
        .filter(|diagnostic| diagnostic.code != "control-command-dropped")
        .map(|diagnostic| {
            let origin = origin_of(diagnostic.line, diagnostic.origin.as_ref());
            Diagnostic::current(
                "rspice.netlist.parser",
                "SPICE-PARSER-WARNING",
                match diagnostic.severity {
                    rspice_core::netlist::DiagnosticSeverity::Warning => {
                        DiagnosticSeverity::Warning
                    }
                    rspice_core::netlist::DiagnosticSeverity::Note => DiagnosticSeverity::Info,
                },
                diagnostic.message.clone(),
            )
            .with_source_location(&origin, editor_source_path)
        })
        .collect::<Vec<_>>();
    // RSpice runs no `.control` script: the block is one note, at its
    // `.control` line, saying so and what became of its commands. A note is
    // not a warning; nothing was asked of the reader.
    if let Some(first) = netlist.control_dispositions.first() {
        let count = |promoted: bool| {
            netlist
                .control_dispositions
                .iter()
                .filter(|record| match record.disposition {
                    rspice_core::netlist::ControlCommandDisposition::Promoted { .. } => promoted,
                    rspice_core::netlist::ControlCommandDisposition::Dropped => !promoted,
                    rspice_core::netlist::ControlCommandDisposition::ConsumedByPromotion {
                        ..
                    } => false,
                })
                .count()
                .to_string()
        };
        let mut origin = origin_of(first.line, first.origin.as_ref());
        if origin.path.is_none() || origin.path == netlist.source_path {
            // The block opens at the last `.control` line before its first
            // command, in the deck's own text.
            if let Some(opens) = buffer
                .lines()
                .take(first.line.saturating_sub(1))
                .enumerate()
                .filter(|(_, line)| {
                    line.trim_start()
                        .get(..8)
                        .is_some_and(|word| word.eq_ignore_ascii_case(".control"))
                })
                .map(|(index, _)| index + 1)
                .last()
            {
                origin.line = opens;
            }
        }
        diagnostics.push(
            Diagnostic::current(
                "rspice.netlist.parser",
                CONTROL_REGION_CODE,
                DiagnosticSeverity::Info,
                messages.format(
                    MessageId::NetlistControlRegionNote,
                    &[("promoted", &count(true)), ("dropped", &count(false))],
                ),
            )
            .with_source_location(&origin, editor_source_path),
        );
    }
    diagnostics
}

fn visible_definitions<'a>(
    reference: &NetlistReference,
    definitions: &'a [NetlistDefinition],
) -> Vec<&'a NetlistDefinition> {
    definitions
        .iter()
        .filter(|definition| definition_visible(reference, definition))
        .collect()
}

fn definition_visible(reference: &NetlistReference, definition: &NetlistDefinition) -> bool {
    match reference.kind {
        ReferenceKind::Model => definition
            .scope
            .as_deref()
            .is_none_or(|scope| scope_visible_from(scope, reference.scope.as_deref())),
        ReferenceKind::Subcircuit => {
            definition.scope.is_none() || definition.scope == reference.scope
        }
    }
}

fn scope_visible_from(definition_scope: &str, reference_scope: Option<&str>) -> bool {
    let Some(reference_scope) = reference_scope else {
        return false;
    };
    reference_scope == definition_scope
        || reference_scope
            .strip_prefix(definition_scope)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn nearest_definition(reference: &str, definitions: &[&NetlistDefinition]) -> Option<String> {
    definitions
        .iter()
        .filter_map(|candidate| {
            let distance = levenshtein(
                &reference.to_ascii_lowercase(),
                &candidate.name.to_ascii_lowercase(),
            );
            (distance <= 2).then_some((distance, candidate.name.clone()))
        })
        .min_by(|(a_distance, a_name), (b_distance, b_name)| {
            a_distance.cmp(b_distance).then_with(|| a_name.cmp(b_name))
        })
        .map(|(_, candidate)| candidate)
}

fn levenshtein(a: &str, b: &str) -> usize {
    if a.is_empty() {
        return b.chars().count();
    }
    if b.is_empty() {
        return a.chars().count();
    }

    let b_chars = b.chars().collect::<Vec<_>>();
    let mut previous = (0..=b_chars.len()).collect::<Vec<_>>();
    let mut current = vec![0usize; b_chars.len() + 1];

    for (i, a_ch) in a.chars().enumerate() {
        current[0] = i + 1;
        for (j, b_ch) in b_chars.iter().enumerate() {
            let substitution = usize::from(a_ch != *b_ch);
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + substitution);
        }
        std::mem::swap(&mut previous, &mut current);
    }

    previous[b_chars.len()]
}

/// Whether the deck defines masters in a file this lint never reads.
///
/// The reference scan sees only the buffer, so a card naming something the
/// buffer does not spell is an unknown reference — unless the deck imports
/// definitions from elsewhere, in which case reporting one is a false positive
/// on every name the imported file supplies. `.include`/`.inc`/`.lib` bring in
/// `.subckt` and `.model` cards; a Verilog-A source directive brings in the
/// modules its file declares, which is the same claim on the master namespace.
///
/// The Verilog-A spellings come from the parser that owns them, so a spelling
/// added there is honoured here rather than listed twice. A malformed
/// directive parses as no directive at all, which costs nothing: this lint
/// only runs once the deck has parsed.
/// The cards of `buffer` that are not comments, each trimmed at its start.
fn cards(buffer: &str) -> impl Iterator<Item = &str> {
    buffer
        .lines()
        .map(str::trim_start)
        .filter(|line| !line.is_empty() && !line.starts_with('*'))
}

/// Whether `buffer` names another file of SPICE cards: `.include`, `.inc`
/// or `.lib`.
fn names_other_files(buffer: &str) -> bool {
    cards(buffer).any(|card| {
        let head = card.split_whitespace().next().unwrap_or_default();
        [".include", ".inc", ".lib"]
            .iter()
            .any(|directive| head.eq_ignore_ascii_case(directive))
    })
}

/// Whether `buffer` names a Verilog-A source.
fn names_veriloga_source(buffer: &str) -> bool {
    cards(buffer).any(|card| rspice_core::netlist::parse_veriloga_source_directive(card).is_some())
}

/// Whether a model or subcircuit called `definition` answers to `reference`.
/// A model also answers to its family's name, the part of its name before a
/// `.`, as a binned `nch.1` answers to `nch`, the way the engine reads it.
fn answers_to(kind: ReferenceKind, definition: &str, reference: &str) -> bool {
    definition.eq_ignore_ascii_case(reference)
        || kind == ReferenceKind::Model
            && definition
                .match_indices('.')
                .any(|(at, _)| at > 0 && definition[..at].eq_ignore_ascii_case(reference))
}

/// Whether a run looking names up in `lookup` finds what `reference` names.
fn finds(lookup: &ModelLookup, reference: &NetlistReference) -> bool {
    let kind = match reference.kind {
        ReferenceKind::Model => DefinitionKind::Model,
        ReferenceKind::Subcircuit => DefinitionKind::Subcircuit,
    };
    lookup
        .sources()
        .iter()
        .any(|source| source.defines(kind, &reference.name))
}

/// The models and subcircuits a parse read, among them what the files a
/// deck names define. Where in those files a name is defined is not read
/// here, so a name they define is known wherever the deck names it.
#[derive(Default)]
struct DefinedElsewhere {
    models: Vec<String>,
    subcircuits: Vec<String>,
}

impl DefinedElsewhere {
    fn read_by(netlist: &rspice_core::Netlist) -> Self {
        fn subcircuits(
            definitions: &[rspice_core::netlist::SubcircuitDef],
            names: &mut Vec<String>,
        ) {
            for definition in definitions {
                names.push(definition.name.clone());
                subcircuits(&definition.nested_subcircuits, names);
            }
        }
        let mut defined = Self {
            models: netlist
                .models
                .iter()
                .map(|model| model.name.clone())
                .collect(),
            subcircuits: Vec::new(),
        };
        subcircuits(&netlist.subcircuits, &mut defined.subcircuits);
        defined
    }

    /// Whether what the parse read defines what `reference` names.
    fn defines(&self, reference: &NetlistReference) -> bool {
        let names = match reference.kind {
            ReferenceKind::Model => &self.models,
            ReferenceKind::Subcircuit => &self.subcircuits,
        };
        names
            .iter()
            .any(|name| answers_to(reference.kind, name, &reference.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Positions in a composed override deck are carried back into the
    /// override's own text, line by line — here an override written with
    /// CRLF endings spliced into a base that uses LF, so the override's bytes
    /// are not one span of the composed deck. A finding in the base keeps no
    /// range and no fix in this text, and says where it is.
    #[test]
    fn composed_positions_are_carried_back_into_the_override() {
        let base = "deck\nM2 d g s b pchh W=1u L=1u\n.model nch nmos\n.model pch pmos\n.end\n";
        let authored = "* override\r\nM1 d g s b nchh W=1u L=1u\r\n";
        let composed =
            rspice_simulation::netlist_preparation::splice_before_terminal_end_card(base, authored);

        let diagnostics = in_authored_text(
            unknown_reference_diagnostics(
                &composed,
                None,
                &[],
                None,
                crate::workbench::MessageCatalog::new(
                    crate::workbench::UiTextLocale::EnglishUnitedStates,
                ),
            ),
            &composed,
            authored,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );
        assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");

        let own = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.message.contains("nchh"))
            .expect("the override's own finding");
        assert_eq!(own.line, Some(1), "the override's second line");
        assert_eq!(&authored[own.span.clone().unwrap()], "nchh");
        let fix = own.fix.as_ref().expect("its fix is kept");
        assert_eq!(&authored[fix.span.clone()], "nchh");
        let mut fixed = authored.to_owned();
        fixed.replace_range(fix.span.clone(), &fix.replacement);
        assert_eq!(fixed, "* override\r\nM1 d g s b nch W=1u L=1u\r\n");

        let base_finding = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.message.contains("pchh"))
            .expect("the base's finding");
        assert!(
            base_finding.message.ends_with("(in the generated netlist)"),
            "{}",
            base_finding.message,
        );
        assert_eq!(base_finding.line, None);
        assert_eq!(base_finding.source_line, None);
        assert!(base_finding.span.is_none() && base_finding.fix.is_none());
        assert!(
            base_finding.canonical.quick_fixes.is_empty(),
            "no fix of the composed deck survives into this text",
        );
    }

    #[test]
    fn unknown_model_lint_suggests_nearest_known_model() {
        let src = "deck\nM1 d g s b nchh W=1u L=1u\n.model nch nmos\n.end\n";

        let diagnostics = unknown_reference_diagnostics(
            src,
            None,
            &[],
            None,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );

        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
        assert_eq!(&src[diagnostic.span.clone().unwrap()], "nchh");
        assert_eq!(diagnostic.line, Some(1));
        assert!(diagnostic.message.contains("nchh"));
        let fix = diagnostic.fix.as_ref().unwrap();
        assert_eq!(fix.replacement, "nch");
        assert_eq!(&src[fix.span.clone()], "nchh");
        assert_eq!(diagnostic.canonical.code.as_ref(), "SPICE-UNKNOWN-MODEL");
        assert_eq!(diagnostic.canonical.quick_fixes.len(), 1);
        assert_eq!(
            diagnostic.canonical.quick_fixes[0].edits[0].replacement,
            "nch"
        );
        let serialized = serde_json::to_value(diagnostic).unwrap();
        for field in [
            "diagnosticId",
            "code",
            "severity",
            "source",
            "documentId",
            "range",
            "message",
            "details",
            "relatedLocations",
            "quickFixes",
            "suppression",
            "revision",
            "validationId",
            "currentness",
            "affectedConsumers",
        ] {
            assert!(serialized.get(field).is_some(), "missing {field}");
        }
    }

    #[test]
    fn unknown_subckt_lint_suggests_nearest_known_subckt() {
        let src = "deck\nX1 in out invv\n.subckt inv in out\n.ends\n.end\n";

        let diagnostics = unknown_reference_diagnostics(
            src,
            None,
            &[],
            None,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );

        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(&src[diagnostic.span.clone().unwrap()], "invv");
        assert!(diagnostic.message.contains("invv"));
        assert_eq!(diagnostic.fix.as_ref().unwrap().replacement, "inv");
    }

    /// A binned model answers to its family's name, as the engine picks a
    /// bin of `nch` for `M1 ... nch`; a name that is only a bin's prefix
    /// without the `.` is not one.
    #[test]
    fn a_binned_model_answers_to_its_family_name() {
        let src = "deck\nM1 d g s b nch W=1u L=1u\nM2 d g s b nc W=1u L=1u\n\
                   .model nch.1 nmos\n.model nch.2 nmos\n.end\n";

        let diagnostics = unknown_reference_diagnostics(
            src,
            None,
            &[],
            None,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );

        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>(),
            ["Unknown model 'nc' in this deck."]
        );
    }

    /// A name the lookup a run of the deck is given defines is known, a
    /// family of binned cards by its own name too; a name no source of it
    /// defines, and a subcircuit named only as a card, are still unknown.
    #[test]
    fn a_name_the_runs_lookup_finds_is_known() {
        use rspice_model_library::lookup::{ModelSource, SourceDefinitions};

        let src = "deck\nD1 a 0 VD4148\nD2 a 0 VD9999\nM1 d g s b nch W=1u L=1u\n\
                   X1 a b nfet\nX2 a b vd4148\n.end\n";
        let lookup = ModelLookup::new(
            Vec::new(),
            vec![SourceDefinitions::new(
                ModelSource::File("vendor".to_owned()),
                ["vd4148", "nch.1", "nch.2"],
                ["nfet"],
            )],
        );

        let diagnostics = unknown_reference_diagnostics(
            src,
            None,
            &[],
            Some(&lookup),
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );

        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| &src[diagnostic.span.clone().unwrap()])
                .collect::<Vec<_>>(),
            ["VD9999", "vd4148"],
            "{diagnostics:?}"
        );
    }

    /// A deck that names another file is checked only against what a parse
    /// read from it: with no such parse, nothing it names is unknown.
    #[test]
    fn unknown_reference_lint_skips_decks_whose_includes_were_not_read() {
        let src = "deck\n.include models.scs\nM1 d g s b nchh W=1u L=1u\n.end\n";

        let diagnostics = unknown_reference_diagnostics(
            src,
            None,
            &[],
            None,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );

        assert!(diagnostics.is_empty());
    }

    /// A Verilog-A source directive declares masters the buffer never spells,
    /// exactly as `.include` declares subcircuits it never spells. Every
    /// spelling of it has to silence the unknown-master lint, or a deck that
    /// compiles its own device reads as a deck full of typos.
    #[test]
    fn unknown_reference_lint_skips_decks_with_a_veriloga_source() {
        let bare = "deck\nX1 a k my_diode\n.end\n";
        assert_eq!(
            unknown_reference_diagnostics(
                bare,
                None,
                &[],
                None,
                crate::workbench::MessageCatalog::new(
                    crate::workbench::UiTextLocale::EnglishUnitedStates
                )
            )
            .len(),
            1,
            "a master nothing declares is still reported"
        );

        for directive in [".va", ".veriloga", ".hdl", ".vams", ".verilog"] {
            for cased in [
                directive.to_ascii_lowercase(),
                directive.to_ascii_uppercase(),
            ] {
                let src = format!("deck\n{cased} \"models/dev.va\"\nX1 a k my_diode\n.end\n");
                assert!(
                    unknown_reference_diagnostics(
                        &src,
                        None,
                        &[],
                        None,
                        crate::workbench::MessageCatalog::new(
                            crate::workbench::UiTextLocale::EnglishUnitedStates
                        )
                    )
                    .is_empty(),
                    "{cased} declares the master"
                );
            }
        }

        // A card that only looks like one of them is not one.
        let near_miss = "deck\n.vams2 \"models/dev.va\"\nX1 a k my_diode\n.end\n";
        assert_eq!(
            unknown_reference_diagnostics(
                near_miss,
                None,
                &[],
                None,
                crate::workbench::MessageCatalog::new(
                    crate::workbench::UiTextLocale::EnglishUnitedStates
                )
            )
            .len(),
            1
        );
    }

    #[test]
    fn unknown_model_lint_does_not_resolve_sibling_local_model() {
        let src = "deck\n.subckt amp in out\n.model nch nmos\n.ends\n.subckt buf in out\nM1 out in 0 0 nch\n.ends\n.end\n";

        let diagnostics = unknown_reference_diagnostics(
            src,
            None,
            &[],
            None,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(&src[diagnostics[0].span.clone().unwrap()], "nch");
        assert!(diagnostics[0].fix.is_none());
    }

    #[test]
    fn parser_warnings_convert_to_editor_diagnostics() {
        let src = "deck\nV1 in 0 1\nR1 in 0 1k\n.options vendorcompat=1\n.end\n";
        let netlist = rspice_core::Netlist::parse(src).expect("deck parses with warning");
        let diagnostics = parser_diagnostics(
            &netlist,
            src,
            None,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
        );

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(diagnostics[0].line, Some(3));
        assert!(
            diagnostics[0]
                .message
                .to_ascii_lowercase()
                .contains("vendorcompat")
        );
    }
}
