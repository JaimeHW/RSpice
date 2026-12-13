//! What the Verilog-A editor offers and explains at the caret: the completion
//! list, what a name is, and the signature of the call being written.
//!
//! Everything here reads source text, the classified lines the editor's
//! highlighter keeps ([`SourceLines`]) and the editor's reading of the
//! source ([`FileReading`]), and answers in plain values; the editor draws
//! the answers. The language comes from [`VerilogACatalog`], the source's
//! own names and macros from the reading, which the check that follows the
//! writer's pauses makes off the editor's thread: nothing here reads the
//! source whole. A word in a comment or a string is not code and gets no
//! answer, except the file name of an `` `include ``, which is completed
//! like any other name.

use std::ops::Range;
use std::sync::Arc;

use rspice_veriloga::source_reading::{MacroDefinition, SymbolKind};

use crate::workbench::text_editor::text_editor_commands::veriloga_syntax::{
    SyntaxClass, SyntaxSpan,
};

use super::veriloga_catalog::{CatalogKind, VerilogACatalog};
use super::veriloga_reading::FileReading;

/// The source's lines as the highlighter reads them: each line's classified
/// spans, read in the state the lines above it leave, and where each line
/// starts. Every answer reads only the lines it needs.
pub(crate) trait SourceLines {
    /// The zero-based line holding byte `offset`.
    fn line_of(&self, offset: usize) -> usize;
    /// The byte zero-based `line` starts at.
    fn line_start(&self, line: usize) -> usize;
    /// The spans of zero-based `line` and the line's text.
    fn spans(&mut self, line: usize) -> (Arc<[SyntaxSpan]>, String);
}

/// What the caret is in the middle of writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueryKind {
    /// A plain name.
    Name,
    /// A `$` system function or task.
    System,
    /// A backtick directive or macro.
    Directive,
    /// The file name of an `` `include ``.
    Include,
}

/// The word being completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompletionQuery {
    pub kind: QueryKind,
    /// The bytes an accepted completion replaces, ending at the caret.
    pub range: Range<usize>,
    /// What is written so far, without the `$` or backtick of its kind.
    pub prefix: String,
}

/// One row of the completion list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub kind: &'static str,
    pub label: String,
    /// How it is written or declared: `(expr [, abstol])`.
    pub detail: String,
    pub description: String,
    pub insert: String,
}

/// What a name under the caret or the pointer is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameInformation {
    /// `ddt(expr [, abstol])`, or a declared name.
    pub title: String,
    pub kind: &'static str,
    /// What its declaration says: `parameter real = 1e5 from (0:inf)`.
    pub detail: Option<String>,
    pub description: Option<String>,
}

impl NameInformation {
    /// The name and what it is, on one line, for a screen reader.
    pub(crate) fn sentence(&self) -> String {
        let mut sentence = format!("{}: {}", self.title, self.kind);
        for part in [self.detail.as_deref(), self.description.as_deref()]
            .into_iter()
            .flatten()
        {
            sentence.push_str(". ");
            sentence.push_str(part.trim_end_matches('.'));
        }
        sentence.push('.');
        sentence
    }
}

/// A call around the caret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallContext {
    pub name: String,
    /// Zero-based position of the argument being written.
    pub argument: usize,
    /// The byte of the call's `(`.
    pub open: usize,
}

/// A call's signature split around the argument being written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SignatureHelp {
    pub before: String,
    /// Empty when no argument of the signature is being written.
    pub active: String,
    pub after: String,
    pub description: String,
}

impl SignatureHelp {
    pub(crate) fn signature(&self) -> String {
        format!("{}{}{}", self.before, self.active, self.after)
    }
}

/// The classified spans of the line holding byte `offset`, that line's start
/// byte, and its text.
fn line_spans(lines: &mut dyn SourceLines, offset: usize) -> (Arc<[SyntaxSpan]>, usize, String) {
    let line = lines.line_of(offset);
    let (spans, text) = lines.spans(line);
    (spans, lines.line_start(line), text)
}

/// The class of the span that holds the text just before `column` (a byte of
/// the line), if any does.
fn class_before(spans: &[SyntaxSpan], column: usize) -> Option<&SyntaxSpan> {
    spans
        .iter()
        .find(|span| span.range.start < column && column <= span.range.end)
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// The start of the word that ends at byte `end` of `source`.
fn word_start(source: &str, end: usize) -> usize {
    source[..end]
        .char_indices()
        .rev()
        .take_while(|(_, character)| is_word_character(*character))
        .last()
        .map_or(end, |(index, _)| index)
}

/// What the caret at byte `caret` is in the middle of writing, or `None`
/// where nothing completes: a comment, a string, an attribute, a number, or
/// after a `.`.
pub(crate) fn completion_query(
    source: &str,
    caret: usize,
    lines: &mut dyn SourceLines,
) -> Option<CompletionQuery> {
    let (spans, line_start, line) = line_spans(lines, caret);
    let line = line.as_str();
    let column = caret.checked_sub(line_start)?.min(line.len());
    let holder = class_before(&spans, column);
    match holder.map(|span| span.class) {
        Some(SyntaxClass::Comment | SyntaxClass::Attribute) => return None,
        Some(SyntaxClass::String) => return include_query(line, line_start, column, &spans),
        _ => {}
    }
    let start = word_start(source, caret);
    let prefix = &source[start..caret];
    if prefix.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let before = source[..start].chars().next_back();
    let (kind, from) = match before {
        Some('$') => (QueryKind::System, start - 1),
        Some('`') => (QueryKind::Directive, start - 1),
        Some('.') => return None,
        _ => (QueryKind::Name, start),
    };
    Some(CompletionQuery {
        kind,
        range: from..caret,
        prefix: prefix.to_owned(),
    })
}

/// The file name being written in the string of an `` `include `` on `line`.
fn include_query(
    line: &str,
    line_start: usize,
    column: usize,
    spans: &[SyntaxSpan],
) -> Option<CompletionQuery> {
    let (index, string) = spans.iter().enumerate().find(|(_, span)| {
        span.class == SyntaxClass::String && span.range.contains(&(column - 1))
    })?;
    let directive = index.checked_sub(1).map(|before| &spans[before])?;
    if directive.class != SyntaxClass::Directive || &line[directive.range.clone()] != "`include" {
        return None;
    }
    // Inside the quotes: after the opening one, not past the closing one.
    let inner = string.range.start + 1;
    if column < inner {
        return None;
    }
    Some(CompletionQuery {
        kind: QueryKind::Include,
        range: line_start + inner..line_start + column,
        prefix: line[inner..column].to_owned(),
    })
}

fn matches_prefix(name: &str, prefix: &str) -> bool {
    name.len() >= prefix.len()
        && name
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// The text after a callable's name in the list: `(expr [, abstol])`.
fn argument_list(signature: &str, name: &str) -> String {
    signature.strip_prefix(name).unwrap_or(signature).to_owned()
}

/// The completions of `query`, the file's own names first where a plain name
/// is being written.
///
/// `reading` is the editor's reading of the source, once there is one;
/// `include_files` the project files an `` `include `` may name. An exact
/// match is left out unless the list was `asked_for`, so that a finished word
/// does not keep a list open by itself.
pub(crate) fn candidates(
    query: &CompletionQuery,
    source: &str,
    reading: Option<&FileReading>,
    include_files: &[String],
    asked_for: bool,
) -> Vec<Candidate> {
    let catalog = VerilogACatalog::get();
    let caret = query.range.end;
    // A `(` already written after the caret is the call's own.
    let paren_follows = source[caret..]
        .trim_start_matches([' ', '\t'])
        .starts_with('(');
    let opening = |insert: String, callable: bool| {
        if callable && !paren_follows {
            format!("{insert}(")
        } else {
            insert
        }
    };
    let keep = |name: &str| {
        matches_prefix(name, &query.prefix)
            && (asked_for || !name.eq_ignore_ascii_case(&query.prefix))
    };
    let from_catalog = |kinds: &[CatalogKind], out: &mut Vec<Candidate>| {
        let mut listed = catalog
            .entries()
            .iter()
            .filter(|entry| kinds.contains(&entry.kind))
            .filter(|entry| keep(entry.name.trim_start_matches(['$', '`'])))
            .collect::<Vec<_>>();
        listed.sort_by(|left, right| left.name.cmp(&right.name));
        for entry in listed {
            let callable = entry.parameters.is_some();
            out.push(Candidate {
                kind: entry.kind.label(),
                label: entry.name.clone(),
                detail: argument_list(&entry.signature(), &entry.name),
                description: entry.description.clone(),
                insert: opening(entry.name.clone(), callable),
            });
        }
    };
    let mut out = Vec::new();
    match query.kind {
        QueryKind::System => {
            from_catalog(
                &[CatalogKind::SystemFunction, CatalogKind::SystemTask],
                &mut out,
            );
        }
        QueryKind::Directive => {
            for (definition, here) in reading.map(source_macros).unwrap_or_default() {
                if keep(&definition.name) {
                    out.push(Candidate {
                        kind: CatalogKind::Macro.label(),
                        label: format!("`{}", definition.name),
                        detail: macro_written(definition),
                        description: if here {
                            "Defined in this file.".to_owned()
                        } else {
                            format!("Defined in {}.", definition_path(reading, definition))
                        },
                        insert: format!("`{}", definition.name),
                    });
                }
            }
            from_catalog(&[CatalogKind::Directive], &mut out);
            let mut macros = catalog
                .entries()
                .iter()
                .filter(|entry| entry.kind == CatalogKind::Macro && keep(&entry.name))
                .collect::<Vec<_>>();
            macros.sort_by(|left, right| left.name.cmp(&right.name));
            for entry in macros {
                out.push(Candidate {
                    kind: entry.kind.label(),
                    label: format!("`{}", entry.name),
                    detail: String::new(),
                    description: entry.description.clone(),
                    insert: format!("`{}", entry.name),
                });
            }
        }
        QueryKind::Include => {
            let closes = source[caret..].starts_with('"');
            let closing = if closes { "" } else { "\"" };
            let headers = catalog
                .entries()
                .iter()
                .filter(|entry| entry.kind == CatalogKind::Header)
                .map(|entry| entry.name.clone());
            let builtin = headers.collect::<Vec<_>>();
            for (path, kind, description) in include_files
                .iter()
                .map(|path| (path.clone(), "file", "A file of this project."))
                .chain(builtin.iter().map(|name| {
                    (
                        name.clone(),
                        CatalogKind::Header.label(),
                        "Standard header built into RSpice.",
                    )
                }))
            {
                if keep(&path) {
                    out.push(Candidate {
                        kind,
                        label: path.clone(),
                        detail: String::new(),
                        description: description.to_owned(),
                        insert: format!("{path}{closing}"),
                    });
                }
            }
        }
        QueryKind::Name => {
            if let Some(reading) = reading {
                let mut visible = reading.visible_at(caret);
                // Stable: within each group the innermost scope stays first.
                visible.sort_by_key(|declaration| {
                    matches!(declaration.kind, SymbolKind::Module | SymbolKind::Block)
                });
                for declaration in visible {
                    if !keep(&declaration.name) {
                        continue;
                    }
                    let callable = declaration.kind == SymbolKind::Function;
                    out.push(Candidate {
                        kind: declaration.kind.label(),
                        label: declaration.name.clone(),
                        detail: beside_kind(declaration.kind.label(), &declaration.detail),
                        description: declaration.description.clone().unwrap_or_default(),
                        insert: opening(declaration.name.clone(), callable),
                    });
                }
            }
            from_catalog(
                &[
                    CatalogKind::Access,
                    CatalogKind::AnalogOperator,
                    CatalogKind::Function,
                ],
                &mut out,
            );
            from_catalog(&[CatalogKind::Constant], &mut out);
            from_catalog(&[CatalogKind::Discipline, CatalogKind::Nature], &mut out);
            let offered = out
                .iter()
                .map(|candidate| candidate.label.clone())
                .collect::<std::collections::BTreeSet<_>>();
            let mut keywords = Vec::new();
            from_catalog(&[CatalogKind::Keyword], &mut keywords);
            out.extend(
                keywords
                    .into_iter()
                    .filter(|candidate| !offered.contains(&candidate.label)),
            );
        }
    }
    out
}

/// The macros the source defines, in its own files, each once by name and
/// with whether the file shown defines it, those it defines first.
fn source_macros(reading: &FileReading) -> Vec<(&MacroDefinition, bool)> {
    let read = reading.reading();
    let mut macros = Vec::<(&MacroDefinition, bool)>::new();
    for definition in &read.macros {
        let own = read
            .file(definition.place.file)
            .is_some_and(|file| !file.built_in);
        if own
            && !macros
                .iter()
                .any(|(known, _)| known.name == definition.name)
        {
            macros.push((definition, definition.place.file == reading.file()));
        }
    }
    macros.sort_by_key(|(_, here)| !*here);
    macros
}

/// The logical path of the file that writes `definition`.
fn definition_path(reading: Option<&FileReading>, definition: &MacroDefinition) -> String {
    reading
        .and_then(|reading| reading.reading().file(definition.place.file))
        .map(|file| file.path.clone())
        .unwrap_or_default()
}

/// A macro's parameters and replacement text, as its `` `define `` writes
/// them, on one line however many it is written over: `(a, b) ((a) + (b))`.
fn macro_written(definition: &MacroDefinition) -> String {
    let body = definition
        .body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if definition.params.is_empty() {
        body
    } else {
        format!("({}) {body}", definition.params.join(", "))
    }
}

/// The word holding byte `offset`, with the `$` or backtick that begins it.
fn word_at(source: &str, offset: usize) -> Option<Range<usize>> {
    let offset = offset.min(source.len());
    if !source.is_char_boundary(offset) {
        return None;
    }
    let forward = source[offset..]
        .char_indices()
        .take_while(|(_, character)| is_word_character(*character))
        .last()
        .map_or(offset, |(index, character)| {
            offset + index + character.len_utf8()
        });
    let mut start = word_start(source, offset);
    if start == forward {
        return None;
    }
    if matches!(source[..start].chars().next_back(), Some('$' | '`')) {
        start -= 1;
    }
    Some(start..forward)
}

/// What the name at byte `offset` is, when it is a name with something to
/// say: declared in the file, or known to the language. A reserved word that
/// is nothing else is not explained, and neither is anything in a comment or
/// a string.
pub(crate) fn information_at(
    source: &str,
    offset: usize,
    reading: Option<&FileReading>,
    lines: &mut dyn SourceLines,
) -> Option<NameInformation> {
    let word = word_at(source, offset)?;
    let (spans, line_start, line) = line_spans(lines, word.start);
    let column = (word.start + 1).saturating_sub(line_start).min(line.len());
    if class_before(&spans, column).is_some_and(|span| {
        matches!(
            span.class,
            SyntaxClass::Comment | SyntaxClass::String | SyntaxClass::Attribute
        )
    }) {
        return None;
    }
    // A name the source itself declares; one a built-in header declares is
    // explained from the catalog below.
    if let Some(reading) = reading
        && let Some(index) = reading
            .name_at(word.start)
            .and_then(|(_, name)| name.declaration)
        && let Some(declaration) = reading.reading().declarations.get(index as usize)
        && reading
            .reading()
            .file(declaration.place.file)
            .is_some_and(|file| !file.built_in)
    {
        return Some(NameInformation {
            title: declaration.name.clone(),
            kind: declaration.kind.label(),
            detail: Some(declaration.detail.clone()),
            description: declaration.description.clone(),
        });
    }
    // A macro the source defines, where it is used or defined.
    if let Some(reading) = reading
        && let Some(definition) = reading
            .macro_use_at(word.start)
            .and_then(|(_, used)| used.definition)
            .or_else(|| {
                reading
                    .macro_defined_at(word.end)
                    .map(|(index, _)| index as u32)
            })
            .and_then(|index| reading.reading().macros.get(index as usize))
        && reading
            .reading()
            .file(definition.place.file)
            .is_some_and(|file| !file.built_in)
    {
        return Some(NameInformation {
            title: format!("`{}", definition.name),
            kind: CatalogKind::Macro.label(),
            detail: Some(macro_written(definition)),
            description: Some(format!(
                "Defined in {}, line {}.",
                definition_path(Some(reading), definition),
                definition.line
            )),
        });
    }
    let entry = VerilogACatalog::get().written(&source[word])?;
    (entry.kind != CatalogKind::Keyword).then(|| NameInformation {
        title: entry.signature(),
        kind: entry.kind.label(),
        detail: None,
        description: Some(entry.description.clone()),
    })
}

/// The innermost call around byte `caret` whose name `known` accepts: a
/// bracket with no name, or with one it refuses (`if (`), is looked through.
/// The text is read back from the caret, skipping comments and strings, to
/// the `;` that ends whatever was open before it.
pub(crate) fn call_at(
    caret: usize,
    known: impl Fn(&str) -> bool,
    lines: &mut dyn SourceLines,
) -> Option<CallContext> {
    let caret_line = lines.line_of(caret);
    // Brackets closed after the one being looked for, and commas at the
    // level of the bracket being looked for.
    let mut depth = 0_usize;
    let mut commas = 0_usize;
    for index in (0..=caret_line).rev() {
        let start = lines.line_start(index);
        let (spans, text) = lines.spans(index);
        let read_to = if index == caret_line {
            caret.saturating_sub(start).min(text.len())
        } else {
            text.len()
        };
        let mut read_to = read_to;
        while !text.is_char_boundary(read_to) {
            read_to -= 1;
        }
        for (at, character) in text[..read_to].char_indices().rev() {
            if spans.iter().any(|span| {
                span.range.contains(&at)
                    && matches!(span.class, SyntaxClass::Comment | SyntaxClass::String)
            }) {
                continue;
            }
            match character {
                ')' | ']' | '}' => depth += 1,
                '(' | '[' | '{' if depth > 0 => depth -= 1,
                '(' | '[' | '{' => {
                    let word_end = text[..at].trim_end().len();
                    let begin = word_start(&text, word_end);
                    let mut name = (character == '(' && begin < word_end)
                        .then(|| text[begin..word_end].to_owned());
                    if let Some(word) = name.as_mut()
                        && let Some(sigil @ ('$' | '`')) = text[..begin].chars().next_back()
                    {
                        word.insert(0, sigil);
                    }
                    if let Some(name) = name.filter(|name| known(name)) {
                        return Some(CallContext {
                            name,
                            argument: commas,
                            open: start + at,
                        });
                    }
                    // Looked through: what is read next is the outer
                    // bracket's.
                    commas = 0;
                }
                ',' if depth == 0 => commas += 1,
                ';' => return None,
                _ => {}
            }
        }
    }
    None
}

/// Whether `name` can be called: a callable of the language, or an analog
/// function of the file.
pub(crate) fn is_callable(name: &str, reading: Option<&FileReading>) -> bool {
    VerilogACatalog::get()
        .written(name)
        .is_some_and(|entry| entry.parameters.is_some())
        || reading.is_some_and(|reading| {
            reading.reading().declarations.iter().any(|declaration| {
                declaration.kind == SymbolKind::Function && declaration.name == name
            }) || macro_named(reading, name).is_some_and(|definition| !definition.params.is_empty())
        })
}

/// The definition of the macro `` `name `` names, among the source's own.
fn macro_named<'a>(reading: &'a FileReading, name: &str) -> Option<&'a MacroDefinition> {
    let name = name.strip_prefix('`')?;
    let read = reading.reading();
    read.macros.iter().find(|definition| {
        definition.name == name
            && read
                .file(definition.place.file)
                .is_some_and(|file| !file.built_in)
    })
}

/// `name(arguments)` split around the argument numbered `argument`.
fn split_arguments(name: &str, arguments: &[String], argument: usize) -> (String, String, String) {
    let mut before = format!("{name}(");
    let mut active = String::new();
    let mut after = String::new();
    for (index, written) in arguments.iter().enumerate() {
        let separator = if index == 0 { "" } else { ", " };
        if index < argument {
            before.push_str(separator);
            before.push_str(written);
        } else if index == argument {
            before.push_str(separator);
            active.clone_from(written);
        } else {
            after.push_str(separator);
            after.push_str(written);
        }
    }
    after.push(')');
    (before, active, after)
}

/// The signature of `call`, with the argument being written marked.
pub(crate) fn signature_help(
    call: &CallContext,
    reading: Option<&FileReading>,
) -> Option<SignatureHelp> {
    if let Some(reading) = reading
        && let Some(function) = reading.reading().declarations.iter().find(|declaration| {
            declaration.kind == SymbolKind::Function && declaration.name == call.name
        })
    {
        let (before, active, after) =
            split_arguments(&function.name, &function.arguments, call.argument);
        return Some(SignatureHelp {
            before,
            active,
            after,
            description: function.detail.clone(),
        });
    }
    if let Some(reading) = reading
        && let Some(definition) = macro_named(reading, &call.name)
    {
        let (before, active, after) =
            split_arguments(&call.name, &definition.params, call.argument);
        return Some(SignatureHelp {
            before,
            active,
            after,
            description: definition.body.trim().to_owned(),
        });
    }
    let entry = VerilogACatalog::get().written(&call.name)?;
    entry.parameters.as_ref()?;
    let (before, active, after) = entry
        .signature_parts(call.argument)
        .unwrap_or_else(|| (entry.signature(), String::new(), String::new()));
    Some(SignatureHelp {
        before,
        active,
        after,
        description: entry.description.clone(),
    })
}

/// A declaration's detail as the completion list shows it beside its kind:
/// without the kind's word at its start, which the kind column says already.
fn beside_kind(kind: &str, detail: &str) -> String {
    detail
        .strip_prefix(kind)
        .filter(|rest| rest.starts_with(' '))
        .map_or(detail, str::trim_start)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_completion_detail_does_not_repeat_its_kind() {
        assert_eq!(
            beside_kind("parameter", "parameter real = 1e5 from (0:inf)"),
            "real = 1e5 from (0:inf)"
        );
        assert_eq!(beside_kind("port", "input electrical"), "input electrical");
        assert_eq!(beside_kind("net", "network"), "network");
    }

    const MODULE: &str = "`include \"disciplines.vams\"\n`define GAIN_LIMIT 10\nmodule amp(in, out);\n  input in;\n  output out;\n  electrical in, out;\n  (* desc=\"Open-loop gain\", units=\"V/V\" *) parameter real gain = 1e5 from (0:inf);\n  real state, slope;\n  branch (out) load;\n  analog function real half;\n    input x;\n    real x;\n    half = x / 2;\n  endfunction\n  analog begin\n    state = ddt(V(in));\n    \n    V(out) <+ gain * state;\n  end\nendmodule\n";

    /// The lines of `source` read from its top, as the highlighter reads
    /// them.
    struct FromTop {
        lines: Vec<(usize, String, Arc<[SyntaxSpan]>)>,
    }

    impl FromTop {
        fn new(source: &str) -> Self {
            use crate::workbench::text_editor::text_editor_commands::veriloga_syntax::{
                LineState, tokenize_line,
            };
            let mut state = LineState::default();
            let mut lines = Vec::new();
            let mut start = 0;
            for line in source.split('\n') {
                let (spans, exit) = tokenize_line(line, state);
                state = exit;
                lines.push((start, line.to_owned(), spans.into()));
                start += line.len() + 1;
            }
            Self { lines }
        }
    }

    impl SourceLines for FromTop {
        fn line_of(&self, offset: usize) -> usize {
            self.lines.partition_point(|(start, ..)| *start <= offset) - 1
        }

        fn line_start(&self, line: usize) -> usize {
            self.lines[line].0
        }

        fn spans(&mut self, line: usize) -> (Arc<[SyntaxSpan]>, String) {
            let (_, text, spans) = &self.lines[line];
            (Arc::clone(spans), text.clone())
        }
    }

    /// The editor's reading of `read`, seen in `now`: what a list or a card
    /// answers from while the text moves on from the last reading.
    fn reading_of(read: &str, now: &str) -> FileReading {
        let bundle = crate::state::ProjectSourceBundle::try_new(
            crate::state::ProjectSourceOwner::ProjectWide,
            "m.va",
            read,
            Vec::new(),
            Vec::new(),
        )
        .expect("a bundle");
        let reading = Arc::new(
            super::super::veriloga_reading::VerilogAReading::read_now(&bundle)
                .expect("the source reads"),
        );
        FileReading::new(reading, "m.va", 1, now).expect("the file is read")
    }

    fn query_at(source: &str, caret: usize) -> Option<CompletionQuery> {
        completion_query(source, caret, &mut FromTop::new(source))
    }

    fn caret_after(source: &str, text: &str) -> usize {
        source.find(text).expect("the text is in the source") + text.len()
    }

    fn labels(candidates: &[Candidate]) -> Vec<&str> {
        candidates
            .iter()
            .map(|candidate| candidate.label.as_str())
            .collect()
    }

    fn with_text_at_blank_line(text: &str) -> (String, usize) {
        let blank = MODULE
            .find("    \n")
            .expect("the blank line of the analog block")
            + 4;
        let mut source = MODULE.to_owned();
        source.insert_str(blank, text);
        (source, blank + text.len())
    }

    fn list(source: &str, caret: usize, asked_for: bool) -> Vec<Candidate> {
        let query = query_at(source, caret).expect("the caret completes");
        let reading = reading_of(MODULE, source);
        candidates(&query, source, Some(&reading), &[], asked_for)
    }

    #[test]
    fn a_dollar_lists_the_system_functions_and_tasks_with_their_signatures() {
        let (source, caret) = with_text_at_blank_line("$");
        let offered = list(&source, caret, false);
        let strobe = offered
            .iter()
            .find(|candidate| candidate.label == "$strobe")
            .expect("$strobe is offered");
        assert_eq!(strobe.detail, "(format [, arg…])");
        assert_eq!(strobe.kind, "task");
        assert_eq!(strobe.insert, "$strobe(");
        let temperature = offered
            .iter()
            .find(|candidate| candidate.label == "$temperature")
            .expect("$temperature is offered");
        assert_eq!(temperature.kind, "function");
        assert_eq!(temperature.insert, "$temperature");
        assert!(
            offered
                .iter()
                .all(|candidate| candidate.label.starts_with('$'))
        );
        let (source, caret) = with_text_at_blank_line("$str");
        assert_eq!(labels(&list(&source, caret, false)), ["$strobe"]);
    }

    /// Asked for inside the analog block, the list leads with what the
    /// module declares.
    #[test]
    fn the_list_inside_an_analog_block_offers_the_modules_own_names_first() {
        let (source, caret) = with_text_at_blank_line("");
        let offered = list(&source, caret, true);
        let names = labels(&offered);
        let first = names
            .iter()
            .position(|name| *name == "ddt")
            .expect("the analog operators are offered too");
        for name in ["in", "out", "gain", "state", "slope", "load", "half"] {
            let place = names
                .iter()
                .position(|listed| listed == &name)
                .unwrap_or_else(|| panic!("{name} is offered in {names:?}"));
            assert!(place < first, "{name} comes before the language's names");
        }
        assert_eq!(
            offered
                .iter()
                .find(|candidate| candidate.label == "half")
                .map(|candidate| candidate.insert.as_str()),
            Some("half(")
        );
        assert_eq!(
            offered
                .iter()
                .find(|candidate| candidate.label == "gain")
                .map(|candidate| candidate.detail.as_str()),
            Some("real = 1e5 from (0:inf)")
        );
        for name in ["begin", "electrical", "V", "Voltage"] {
            assert!(names.contains(&name), "{name} is offered");
        }
    }

    #[test]
    fn a_function_argument_is_offered_only_inside_its_function() {
        let inside = caret_after(MODULE, "half = x");
        let offered = list(MODULE, inside, true);
        assert!(labels(&offered).contains(&"x"));
        let (source, caret) = with_text_at_blank_line("");
        assert!(!labels(&list(&source, caret, true)).contains(&"x"));
    }

    #[test]
    fn a_backtick_lists_directives_and_macros_and_an_include_lists_files() {
        let (source, caret) = with_text_at_blank_line("`");
        let offered = list(&source, caret, false);
        let names = labels(&offered);
        for name in ["`GAIN_LIMIT", "`include", "`ifdef", "`M_PI"] {
            assert!(names.contains(&name), "{name} is offered in {names:?}");
        }
        assert_eq!(names[0], "`GAIN_LIMIT", "the file's own macro comes first");

        let source = "`include \"di\nmodule m; endmodule\n";
        let caret = caret_after(source, "\"di");
        let query = query_at(source, caret).expect("the include is completed");
        assert_eq!(query.kind, QueryKind::Include);
        assert_eq!(query.prefix, "di");
        let files = ["diode_tables.va".to_owned(), "other.va".to_owned()];
        let offered = candidates(&query, source, None, &files, false);
        assert_eq!(labels(&offered), ["diode_tables.va", "disciplines.vams"]);
        assert_eq!(offered[1].insert, "disciplines.vams\"");

        let source = "`include \"di\"\n";
        let caret = caret_after(source, "\"di");
        let query = query_at(source, caret).expect("the include is completed");
        let offered = candidates(&query, source, None, &files, false);
        assert_eq!(offered[1].insert, "disciplines.vams", "the quote is there");
    }

    #[test]
    fn nothing_completes_in_a_comment_a_string_a_number_or_after_a_dot() {
        for (source, written) in [
            ("// gai", "gai"),
            ("/* gai", "gai"),
            ("/*\n gai", "gai"),
            ("$strobe(\"gai", "gai"),
            ("real x = 10p", "10p"),
            ("foo.ba", "ba"),
            ("(* gai", "gai"),
        ] {
            let caret = caret_after(source, written);
            assert_eq!(query_at(source, caret), None, "{source}");
        }
    }

    #[test]
    fn an_exact_match_closes_the_list_unless_it_was_asked_for_and_a_paren_is_kept() {
        let (source, caret) = with_text_at_blank_line("ddt");
        assert!(!labels(&list(&source, caret, false)).contains(&"ddt"));
        assert!(labels(&list(&source, caret, true)).contains(&"ddt"));
        let (source, caret) = with_text_at_blank_line("dd(V(in))");
        let caret = caret - "(V(in))".len();
        let offered = list(&source, caret, false);
        assert_eq!(
            offered
                .iter()
                .find(|candidate| candidate.label == "ddt")
                .map(|candidate| candidate.insert.as_str()),
            Some("ddt"),
            "the call's parenthesis is already written"
        );
    }

    #[test]
    fn a_name_explains_itself_from_its_declaration_or_the_language() {
        let reading = reading_of(MODULE, MODULE);
        let at = |written: &str| {
            information_at(
                MODULE,
                caret_after(MODULE, written) - 1,
                Some(&reading),
                &mut FromTop::new(MODULE),
            )
        };
        let ddt = at("state = ddt").expect("ddt");
        assert_eq!(ddt.title, "ddt(expr [, abstol])");
        assert_eq!(ddt.kind, "operator");
        assert_eq!(ddt.description.as_deref(), Some("Time derivative of expr."));
        let gain = at("<+ gain").expect("gain");
        assert_eq!(gain.title, "gain");
        assert_eq!(gain.kind, "parameter");
        assert_eq!(
            gain.detail.as_deref(),
            Some("parameter real = 1e5 from (0:inf)")
        );
        assert_eq!(gain.description.as_deref(), Some("Open-loop gain (V/V)"));
        assert_eq!(
            gain.sentence(),
            "gain: parameter. parameter real = 1e5 from (0:inf). Open-loop gain (V/V)."
        );
        assert_eq!(
            at("analog").map(|_| ()),
            None,
            "a plain keyword says nothing"
        );
        let source = "// ddt\n$strobe(\"ddt\");\n$temperature;\n`M_PI;\n";
        let at = |written: &str, nth: usize| {
            let offset = source
                .match_indices(written)
                .nth(nth)
                .expect("the text is in the source")
                .0;
            information_at(source, offset + 1, None, &mut FromTop::new(source))
                .map(|info| info.title)
        };
        assert_eq!(at("ddt", 0), None, "in a comment");
        assert_eq!(at("ddt", 1), None, "in a string");
        assert_eq!(at("$temperature", 0).as_deref(), Some("$temperature"));
        assert_eq!(at("`M_PI", 0).as_deref(), Some("M_PI"));
    }

    #[test]
    fn signature_help_marks_the_argument_being_written() {
        let reading = reading_of(MODULE, MODULE);
        let known = |name: &str| is_callable(name, Some(&reading));
        let help_at = |source: &str, caret: usize| {
            let call = call_at(caret, known, &mut FromTop::new(source))?;
            signature_help(&call, Some(&reading))
        };
        let source = "x = ddt(";
        let help = help_at(source, source.len()).expect("the call");
        assert_eq!(help.before, "ddt(");
        assert_eq!(help.active, "expr");
        assert_eq!(help.after, " [, abstol])");
        assert_eq!(help.signature(), "ddt(expr [, abstol])");
        let source = "x = ddt(V(a, b), ";
        let help = help_at(source, source.len()).expect("the call");
        assert_eq!(help.active, "abstol", "the inner call's comma is its own");
        let source = "x = ddt((a + b), 1, ";
        let help = help_at(source, source.len()).expect("the call");
        assert_eq!(help.active, "", "past the last argument nothing is marked");
        assert_eq!(help.before, "ddt(expr [, abstol])");
        let source = "x = V(";
        assert_eq!(
            help_at(source, source.len()).map(|help| help.active),
            Some("node".to_owned())
        );
        let source = "$strobe(\"a, (b\", ";
        let help = help_at(source, source.len()).expect("a string holds no commas");
        assert_eq!(help.active, "arg…");
        let source = "laplace_nd(V(in), {1, 2";
        let help = help_at(source, source.len()).expect("the call");
        assert_eq!(help.active, "numerator");
        let source = "x = half(";
        let help = help_at(source, source.len()).expect("the file's own function");
        assert_eq!(help.before, "half(");
        assert_eq!(help.active, "x");
        let source = "if (a";
        assert_eq!(help_at(source, source.len()), None);
        let source = "x = ddt(a);\ny = (b";
        assert_eq!(help_at(source, source.len()), None, "a statement ended it");
        let source = "x = transition(a,\n  // comma, in a comment\n  ";
        assert_eq!(
            help_at(source, source.len()).map(|help| help.active),
            Some("[td]".replace(['[', ']'], ""))
        );
    }

    /// A macro written over several lines is explained on one, its runs of
    /// spaces read as one.
    #[test]
    fn a_macro_written_over_lines_is_explained_on_one() {
        let source = "`include \"disciplines.vams\"\n`define TWICE(x) \\\n    ((x) +   \\\n     (x))\nmodule m(p);\n  inout p;\n  electrical p;\n  analog V(p) <+ `TWICE(V(p));\nendmodule\n";
        let reading = reading_of(source, source);
        let hover = information_at(
            source,
            caret_after(source, "<+ `TW"),
            Some(&reading),
            &mut FromTop::new(source),
        )
        .expect("the macro is explained");
        assert_eq!(hover.detail.as_deref(), Some("(x) ((x) + (x))"));
    }

    /// A macro the source defines explains itself where it is used, offers
    /// its arguments as a call does, and is listed after a backtick with the
    /// file that defines it.
    #[test]
    fn a_macro_explains_itself_and_its_arguments() {
        let source = "`include \"disciplines.vams\"\n`define SQUARE(x) ((x) * (x))\nmodule m(p);\n  inout p;\n  electrical p;\n  analog V(p) <+ `SQUARE(V(p));\nendmodule\n";
        let reading = reading_of(source, source);
        let hover = information_at(
            source,
            caret_after(source, "<+ `SQ"),
            Some(&reading),
            &mut FromTop::new(source),
        )
        .expect("the macro is explained");
        assert_eq!(hover.title, "`SQUARE");
        assert_eq!(hover.detail.as_deref(), Some("(x) ((x) * (x))"));
        assert_eq!(
            hover.description.as_deref(),
            Some("Defined in m.va, line 2.")
        );

        let writing = source.replace("`SQUARE(V(p));", "`SQUARE(");
        let caret = caret_after(&writing, "`SQUARE(");
        let call = call_at(
            caret,
            |name| is_callable(name, Some(&reading)),
            &mut FromTop::new(&writing),
        )
        .expect("the macro's call");
        let help = signature_help(&call, Some(&reading)).expect("its arguments");
        assert_eq!(
            (help.before.as_str(), help.active.as_str()),
            ("`SQUARE(", "x")
        );
    }
}
