//! Verilog-A/AMS syntax classes for the source editor, read a line at a time
//! through the compiler's own lexer.
//!
//! A line is read from the state the line before it left: inside a block
//! comment, inside a string a backslash carried over, inside an attribute,
//! or partway through a declaration. The text the lexer skips between two
//! tokens is comment, and a stretch it refuses, as a half-typed line holds,
//! is stepped over so the rest of the line still reads as code.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use ropey::Rope;
use rspice_veriloga::error::LexerErrorKind;
use rspice_veriloga::language_catalog::BuiltinKind;
use rspice_veriloga::{Lexer, SourceId, Token, TokenKind};

use crate::workbench::text_editor::text_document_model::TextDocumentModel;

/// What a stretch of Verilog-A source is, for the ink it is painted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxClass {
    /// Names, operators and punctuation: the editor's plain text.
    Text,
    Keyword,
    /// A discipline or a nature, or a nature's access function.
    Discipline,
    /// A system function or task: `$temperature`.
    SystemTask,
    /// An analog operator or filter: `ddt`, `transition`, `laplace_nd`.
    AnalogOperator,
    /// A built-in mathematical function: `exp`, `sqrt`, `pow`.
    Function,
    /// The contribution operator `<+`.
    Contribution,
    Number,
    String,
    Comment,
    /// A compiler directive: `` `include ``, `` `ifdef ``.
    Directive,
    /// A macro's use: `` `M_PI ``, `` `MAX(a, b) ``.
    Macro,
    /// An attribute instance, `(* … *)`.
    Attribute,
    /// The name a module declares.
    ModuleName,
    /// A port's name where the module header or a direction declares it.
    PortName,
    /// A parameter's name where it is declared.
    ParameterName,
}

/// One classified stretch of a line, in bytes of that line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxSpan {
    pub range: Range<usize>,
    pub class: SyntaxClass,
}

/// The declaration a line ends partway through, which names the identifiers
/// the next line declares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
enum Declaration {
    #[default]
    None,
    /// After `module`: the next name is the module's.
    ModuleName,
    /// The module's port list, up to its `;`.
    ModuleHeader,
    /// An `input`, `output` or `inout` declaration.
    Ports,
    /// A `parameter`, `localparam` or `aliasparam` declaration; a name is
    /// declared next unless a default is being read.
    Parameters { expects_name: bool },
    /// After `discipline` or `nature`: the next name is the one declared.
    TypeName,
}

/// What a line leaves open for the line after it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct LineState {
    block_comment: bool,
    /// A string whose line ended in a backslash, which continues it.
    string: bool,
    attribute: bool,
    declaration: Declaration,
    /// Brackets open inside the declaration.
    depth: u8,
}

impl LineState {
    /// Whether the next line starts inside a block comment or a string.
    pub fn inside_literal(self) -> bool {
        self.block_comment || self.string
    }
}

/// The functions and analog operators the compiler knows by their plain
/// names, by what each is, and the words the parser takes as keywords by
/// their text: the compiler's own tables.
struct LanguageNames {
    calls: HashMap<&'static str, BuiltinKind>,
    contextual: HashSet<&'static str>,
    directives: HashSet<&'static str>,
}

fn language_names() -> &'static LanguageNames {
    static NAMES: OnceLock<LanguageNames> = OnceLock::new();
    NAMES.get_or_init(|| LanguageNames {
        calls: rspice_veriloga::language_catalog::builtins()
            .filter(|(_, kind)| matches!(kind, BuiltinKind::Function | BuiltinKind::AnalogOperator))
            .collect(),
        contextual: rspice_veriloga::language_catalog::contextual_keywords().collect(),
        directives: rspice_veriloga::language_catalog::directives().collect(),
    })
}

/// The analog events an event control names without a call.
const ANALOG_EVENTS: &[&str] = &["initial_step", "final_step"];

/// The disciplines and natures the standard header declares, and the access
/// functions of its natures, read from the header the compiler ships.
struct StandardNames {
    types: HashSet<&'static str>,
    access: HashSet<&'static str>,
}

fn standard_names() -> &'static StandardNames {
    static NAMES: OnceLock<StandardNames> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = StandardNames {
            types: HashSet::new(),
            access: HashSet::new(),
        };
        for line in rspice_veriloga::stdlib::DISCIPLINES_VAMS.lines() {
            let line = line.trim();
            let name = |rest: &'static str| rest.trim_end_matches(';').trim();
            if let Some(rest) = line
                .strip_prefix("discipline ")
                .or_else(|| line.strip_prefix("nature "))
            {
                names.types.insert(name(rest));
            } else if let Some(rest) = line
                .strip_prefix("access")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
            {
                names.access.insert(name(rest));
            }
        }
        names
    })
}

fn line_source() -> SourceId {
    static SOURCE: OnceLock<SourceId> = OnceLock::new();
    *SOURCE
        .get_or_init(|| rspice_veriloga::SourceMap::new().add_source("editor line", String::new()))
}

/// Classify `line`, which holds no line break, read from `entry`; returns its
/// spans in order and the state it leaves for the next line. Whitespace
/// between spans is left out.
pub fn tokenize_line(line: &str, entry: LineState) -> (Vec<SyntaxSpan>, LineState) {
    let mut reader = LineReader {
        line,
        spans: Vec::new(),
        state: entry,
        number_end: None,
        defines_name: false,
        attribute_star: false,
        attribute_close: false,
    };
    reader.read();
    (reader.spans, reader.state)
}

struct LineReader<'a> {
    line: &'a str,
    spans: Vec<SyntaxSpan>,
    state: LineState,
    /// Where the number just read ends: a word glued to it is its unit.
    number_end: Option<usize>,
    /// The name after `` `define `` is the macro it defines.
    defines_name: bool,
    /// The `*` of an attribute's opening `(*` is next.
    attribute_star: bool,
    /// The `)` of an attribute's closing `*)` is next.
    attribute_close: bool,
}

impl LineReader<'_> {
    fn push(&mut self, range: Range<usize>, class: SyntaxClass) {
        if range.start < range.end {
            self.spans.push(SyntaxSpan { range, class });
        }
    }

    fn read(&mut self) {
        let length = self.line.len();
        let mut position = 0;
        if self.state.block_comment {
            match self.line.find("*/") {
                Some(end) => {
                    self.push(0..end + 2, SyntaxClass::Comment);
                    self.state.block_comment = false;
                    position = end + 2;
                }
                None => {
                    self.push(0..length, SyntaxClass::Comment);
                    return;
                }
            }
        }
        if self.state.string {
            match string_end(self.line) {
                Some(end) => {
                    self.push(0..end, SyntaxClass::String);
                    self.state.string = false;
                    position = end;
                }
                None => {
                    self.push(0..length, SyntaxClass::String);
                    self.state.string = continues_string(self.line);
                    return;
                }
            }
        }
        while position < length {
            let rest = &self.line[position..];
            let mut lexer = Lexer::new(rest, line_source());
            let mut skipped_from = position;
            let refused = loop {
                match lexer.next_token() {
                    Ok(token) => {
                        let start = position + token.span.start as usize;
                        self.skipped(skipped_from..start);
                        if token.kind == TokenKind::Eof {
                            break None;
                        }
                        skipped_from = self.token(position, &token);
                    }
                    Err(error) => break Some(error),
                }
            };
            let Some(error) = refused else {
                return;
            };
            let start = position + error.span.start as usize;
            let end = (position + error.span.end as usize).min(length);
            self.skipped(skipped_from..start);
            match error.kind {
                LexerErrorKind::UnterminatedComment => {
                    self.push(start..length, SyntaxClass::Comment);
                    self.state.block_comment = true;
                    return;
                }
                LexerErrorKind::UnterminatedString => {
                    self.push(start..length, SyntaxClass::String);
                    self.state.string = continues_string(&self.line[start..]);
                    return;
                }
                kind => {
                    let next = if end > start {
                        end
                    } else {
                        start + self.line[start..].chars().next().map_or(1, char::len_utf8)
                    };
                    let class = if matches!(kind, LexerErrorKind::InvalidNumber(_)) {
                        SyntaxClass::Number
                    } else {
                        SyntaxClass::Text
                    };
                    self.push(start..next, class);
                    position = next;
                }
            }
        }
    }

    /// Text the lexer stepped over between two tokens: blanks, and the
    /// comments among them.
    fn skipped(&mut self, range: Range<usize>) {
        let text = &self.line[range.clone()];
        let trimmed = text.trim_start();
        if trimmed.is_empty() {
            return;
        }
        let start = range.start + (text.len() - trimmed.len());
        let end = range.start + text.trim_end().len();
        self.push(start..end, SyntaxClass::Comment);
    }

    /// Classify `token`, read from `offset`, and return where the text the
    /// lexer skips next begins.
    fn token(&mut self, offset: usize, token: &Token) -> usize {
        let start = offset + token.span.start as usize;
        let mut end = offset + token.span.end as usize;
        let number_end = self.number_end.take();
        let text = token.text.as_deref().unwrap_or_default();
        if self.state.attribute {
            let class = if token.kind == TokenKind::StringLiteral {
                SyntaxClass::String
            } else {
                SyntaxClass::Attribute
            };
            self.push(start..end, class);
            if self.attribute_star {
                self.attribute_star = false;
            } else if self.attribute_close && token.kind == TokenKind::RParen {
                self.attribute_close = false;
                self.state.attribute = false;
            } else if matches!(token.kind, TokenKind::Star | TokenKind::StarStar)
                && self.line[end..].starts_with(')')
            {
                self.attribute_close = true;
            }
            return end;
        }
        let class = match token.kind {
            // A directive at the start of its line spans the operand the
            // lexer still reads as tokens: only its name is the directive.
            TokenKind::Directive => {
                end = start + text.len();
                self.defines_name = text == "`define";
                let directive = text
                    .strip_prefix('`')
                    .is_some_and(|name| language_names().directives.contains(name));
                if directive {
                    SyntaxClass::Directive
                } else {
                    SyntaxClass::Macro
                }
            }
            TokenKind::Contribute => SyntaxClass::Contribution,
            TokenKind::IntegerLiteral | TokenKind::RealLiteral | TokenKind::FourStateLiteral => {
                self.number_end = Some(end);
                SyntaxClass::Number
            }
            TokenKind::StringLiteral => SyntaxClass::String,
            TokenKind::SystemIdentifier => SyntaxClass::SystemTask,
            TokenKind::Identifier | TokenKind::EscapedIdentifier => {
                if number_end == Some(start) {
                    // A time unit glued to its number is part of it, as in
                    // `` `timescale 1ns/1ps ``; any other word glued to one,
                    // the `F` of a SPICE `10nF`, is no part of a number.
                    if text == "s" {
                        SyntaxClass::Number
                    } else {
                        SyntaxClass::Text
                    }
                } else {
                    self.identifier(text, end)
                }
            }
            TokenKind::LParen
                if self.line[end..].starts_with('*') && !self.line[end..].starts_with("*)") =>
            {
                self.state.attribute = true;
                self.attribute_star = true;
                SyntaxClass::Attribute
            }
            kind if starts_word(text) => self.keyword(kind),
            kind => {
                self.punctuation(kind);
                SyntaxClass::Text
            }
        };
        self.push(start..end, class);
        end
    }

    fn keyword(&mut self, kind: TokenKind) -> SyntaxClass {
        let declaration = &mut self.state.declaration;
        match kind {
            TokenKind::Module | TokenKind::Macromodule | TokenKind::Connectmodule => {
                *declaration = Declaration::ModuleName;
                self.state.depth = 0;
            }
            // A direction inside the header declares a port of its list.
            TokenKind::Input | TokenKind::Output | TokenKind::Inout
                if *declaration != Declaration::ModuleHeader =>
            {
                *declaration = Declaration::Ports;
                self.state.depth = 0;
            }
            TokenKind::Parameter | TokenKind::Localparam | TokenKind::Aliasparam => {
                *declaration = Declaration::Parameters { expects_name: true };
                self.state.depth = 0;
            }
            TokenKind::Discipline | TokenKind::Nature => *declaration = Declaration::TypeName,
            TokenKind::Endmodule | TokenKind::Analog | TokenKind::Begin | TokenKind::End => {
                *declaration = Declaration::None;
                self.state.depth = 0;
            }
            _ => {}
        }
        match kind {
            TokenKind::Electrical | TokenKind::Voltage | TokenKind::Current => {
                SyntaxClass::Discipline
            }
            TokenKind::Cross | TokenKind::Above | TokenKind::Timer => SyntaxClass::AnalogOperator,
            _ => SyntaxClass::Keyword,
        }
    }

    fn identifier(&mut self, name: &str, end: usize) -> SyntaxClass {
        if std::mem::take(&mut self.defines_name) {
            return SyntaxClass::Macro;
        }
        let declaration = self.state.declaration;
        match declaration {
            Declaration::ModuleName => {
                self.state.declaration = Declaration::ModuleHeader;
                return SyntaxClass::ModuleName;
            }
            Declaration::TypeName => {
                self.state.declaration = Declaration::None;
                return SyntaxClass::Discipline;
            }
            _ => {}
        }
        let names = standard_names();
        if names.types.contains(name) {
            return SyntaxClass::Discipline;
        }
        let language = language_names();
        if language.contextual.contains(name) {
            return SyntaxClass::Keyword;
        }
        let called = self.line[end..].trim_start().starts_with('(');
        if ANALOG_EVENTS.contains(&name) {
            return SyntaxClass::AnalogOperator;
        }
        match language.calls.get(name) {
            Some(BuiltinKind::AnalogOperator) if called => return SyntaxClass::AnalogOperator,
            Some(BuiltinKind::Function) if called => return SyntaxClass::Function,
            _ => {}
        }
        if called && names.access.contains(name) {
            return SyntaxClass::Discipline;
        }
        let depth = self.state.depth;
        match declaration {
            Declaration::ModuleHeader if depth >= 1 => SyntaxClass::PortName,
            Declaration::Ports if depth == 0 => SyntaxClass::PortName,
            Declaration::Parameters { expects_name: true } if depth == 0 => {
                self.state.declaration = Declaration::Parameters {
                    expects_name: false,
                };
                SyntaxClass::ParameterName
            }
            _ => SyntaxClass::Text,
        }
    }

    /// Follow the brackets, commas and terminators a declaration is read by.
    fn punctuation(&mut self, kind: TokenKind) {
        let state = &mut self.state;
        if kind == TokenKind::Semicolon {
            state.declaration = Declaration::None;
            state.depth = 0;
            return;
        }
        if state.declaration == Declaration::None {
            return;
        }
        match kind {
            TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::LBrace
            | TokenKind::AssignmentPatternStart => state.depth = state.depth.saturating_add(1),
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                state.depth = state.depth.saturating_sub(1);
            }
            TokenKind::Comma if state.depth == 0 => {
                if let Declaration::Parameters { expects_name } = &mut state.declaration {
                    *expects_name = true;
                }
            }
            TokenKind::Assign_ if state.depth == 0 => {
                if let Declaration::Parameters { expects_name } = &mut state.declaration {
                    *expects_name = false;
                }
            }
            _ => {}
        }
    }
}

/// Whether the lexer read `text` as a word: a reserved word keeps its text,
/// an operator has none.
fn starts_word(text: &str) -> bool {
    text.starts_with(|character: char| character.is_ascii_alphabetic())
}

/// Where a string carried over from the line before ends on this line: just
/// after its closing quote.
fn string_end(line: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        match character {
            '"' if !escaped => return Some(index + 1),
            '\\' => escaped = !escaped,
            _ => escaped = false,
        }
    }
    None
}

/// Whether an unterminated string goes on to the next line: its line ends in
/// a backslash that escapes the line break.
fn continues_string(text: &str) -> bool {
    let line = text.trim_end_matches('\r');
    (line.len() - line.trim_end_matches('\\').len()) % 2 == 1
}

/// The bound on remembered line readings: a screenful many times over.
const SPAN_CACHE_LINES: usize = 4096;

/// A line's classified spans and the state it leaves the next line in.
type LineReading = (Arc<[SyntaxSpan]>, LineState);

/// Each line's entry state and its classified spans, kept between frames so a
/// frame reads only the lines it shows and an edit rereads only from where it
/// was made, through the lines it changed, to where the state reading them
/// leaves agrees with the state the unchanged lines after them were read in.
#[derive(Clone, Default)]
pub struct VerilogAHighlighter {
    lines: Vec<LineRecord>,
    /// The text the records describe and the document revision it was.
    text: Option<(Rope, (u64, usize))>,
    /// Leading lines checked against the document this revision.
    verified: usize,
    /// After an edit, the first line past the lines it changed, and the
    /// count of leading lines checked once that line is reached in the
    /// state it was read in before the edit.
    resume: Option<(usize, usize)>,
    /// Each reading of a line: its spans and the state it leaves.
    readings: HashMap<(u64, LineState), LineReading>,
}

#[derive(Clone, Copy)]
struct LineRecord {
    entry: LineState,
    /// The text hash and entry the line was read with when the next line's
    /// entry was taken from it: a line that reads differently now is read
    /// again.
    read: Option<(u64, LineState)>,
}

impl VerilogAHighlighter {
    /// The spans of `logical_line` of `document` and the line's text.
    pub fn line(
        &mut self,
        document: &TextDocumentModel,
        logical_line: usize,
    ) -> (Arc<[SyntaxSpan]>, String) {
        self.line_of(document.rope(), document.revision(), logical_line)
    }

    /// The spans of `logical_line` of the text `rope` at `revision`, and
    /// the line's text: the same reading as [`Self::line`] for a copy of an
    /// editor's text that keeps its revision.
    pub fn line_of(
        &mut self,
        rope: &Rope,
        revision: u64,
        logical_line: usize,
    ) -> (Arc<[SyntaxSpan]>, String) {
        let key = (revision, rope.len_chars());
        if self.text.as_ref().map(|(_, read)| *read) != Some(key) {
            self.realign(rope);
            self.text = Some((rope.clone(), key));
            self.lines.truncate(rope.len_lines().max(1));
        }
        let entry = self.entry_state(rope, logical_line);
        let text = line_text(rope, logical_line);
        (self.read(&text, entry).0, text)
    }

    /// `text` read from `entry`, remembered by both.
    fn read(&mut self, text: &str, entry: LineState) -> LineReading {
        let key = (text_hash(text), entry);
        if let Some((spans, exit)) = self.readings.get(&key) {
            return (Arc::clone(spans), *exit);
        }
        if self.readings.len() >= SPAN_CACHE_LINES {
            self.readings.clear();
        }
        let (spans, exit) = tokenize_line(text, entry);
        let spans: Arc<[SyntaxSpan]> = spans.into();
        self.readings.insert(key, (Arc::clone(&spans), exit));
        (spans, exit)
    }

    /// Fit the records to `text`: keep those of the lines before the
    /// stretch an edit changed and, shifted, those of the lines after it.
    fn realign(&mut self, text: &Rope) {
        let Some((before, _)) = self.text.as_ref() else {
            *self = Self {
                readings: std::mem::take(&mut self.readings),
                ..Self::default()
            };
            return;
        };
        let Some(ChangedLines {
            first,
            old_end,
            new_end,
        }) = changed_lines(before, text)
        else {
            return;
        };
        let checked = self.verified;
        self.verified = checked.min(first);
        self.resume = None;
        if old_end >= self.lines.len() {
            self.lines.truncate(first + 1);
        } else {
            self.lines.splice(
                first + 1..old_end,
                std::iter::repeat_n(
                    LineRecord {
                        entry: LineState::default(),
                        read: None,
                    },
                    new_end - first - 1,
                ),
            );
            if checked >= old_end {
                self.resume = Some((new_end, checked - old_end + new_end));
            }
        }
        if let Some(record) = self.lines.get_mut(first) {
            record.read = None;
        }
    }

    /// The state `logical_line` starts in, read forward from the last line
    /// this revision has already checked.
    fn entry_state(&mut self, rope: &Rope, logical_line: usize) -> LineState {
        if self.lines.is_empty() {
            self.lines.push(LineRecord {
                entry: LineState::default(),
                read: None,
            });
        }
        let target = logical_line.min(rope.len_lines().saturating_sub(1));
        while self.verified < target {
            let line = self.verified;
            if let Some((first_unchanged, checked)) = self.resume
                && line == first_unchanged
            {
                // The first line after the edit starts in the state it was
                // read in before: every line after it reads as it did.
                self.resume = None;
                if self.lines[line]
                    .read
                    .is_some_and(|(_, entry)| entry == self.lines[line].entry)
                {
                    self.verified = checked.min(self.lines.len() - 1).max(line);
                    continue;
                }
            }
            let text = line_text(rope, line);
            let reading = (text_hash(&text), self.lines[line].entry);
            if self.lines[line].read != Some(reading) || self.lines.len() <= line + 1 {
                let exit = self.read(&text, reading.1).1;
                self.lines[line].read = Some(reading);
                match self.lines.get_mut(line + 1) {
                    Some(next) => next.entry = exit,
                    None => self.lines.push(LineRecord {
                        entry: exit,
                        read: None,
                    }),
                }
            }
            self.verified += 1;
        }
        self.lines[target.min(self.lines.len() - 1)].entry
    }
}

/// The lines an edit changed, from the text before it to the text after.
#[derive(Debug, PartialEq, Eq)]
struct ChangedLines {
    /// The first line that may read differently.
    first: usize,
    /// The first line after the change, before it and after it: the lines
    /// from these on are the same text.
    old_end: usize,
    new_end: usize,
}

/// Where `after` differs from `before`, in lines, or `None` when it does not.
/// The unchanged lines after the change start after a line feed in both
/// texts, so a carriage return the edit added or removed before it cannot
/// make the two texts break their lines differently.
fn changed_lines(before: &Rope, after: &Rope) -> Option<ChangedLines> {
    let prefix = common_prefix(before, after);
    if prefix == before.len_bytes() && prefix == after.len_bytes() {
        return None;
    }
    let most = before.len_bytes().min(after.len_bytes()) - prefix;
    let suffix = common_suffix(before, after).min(most);
    let first = before.byte_to_line(prefix).saturating_sub(1);
    let start = before.len_bytes() - suffix;
    let starts_line = |text: &Rope, at: usize| at > 0 && text.byte(at - 1) == b'\n';
    let shared = if starts_line(before, start) && starts_line(after, after.len_bytes() - suffix) {
        suffix
    } else if let Some(feed) = before.bytes_at(start).position(|byte| byte == b'\n') {
        suffix - feed - 1
    } else {
        return Some(ChangedLines {
            first,
            old_end: before.len_lines(),
            new_end: after.len_lines(),
        });
    };
    Some(ChangedLines {
        first,
        old_end: before.byte_to_line(before.len_bytes() - shared),
        new_end: after.byte_to_line(after.len_bytes() - shared),
    })
}

/// The bytes the two texts share from their start.
pub(in crate::workbench::text_editor) fn common_prefix(before: &Rope, after: &Rope) -> usize {
    common_run(before.chunks(), after.chunks(), false)
}

/// The bytes the two texts share up to their end.
pub(in crate::workbench::text_editor) fn common_suffix(before: &Rope, after: &Rope) -> usize {
    fn backwards(text: &Rope) -> ropey::iter::Chunks<'_> {
        text.chunks_at_byte(text.len_bytes()).0.reversed()
    }
    common_run(backwards(before), backwards(after), true)
}

/// The bytes two chunk sequences agree on from their start, or from their
/// end when `backwards`, where the chunks come last first.
fn common_run<'a>(
    mut left: impl Iterator<Item = &'a str>,
    mut right: impl Iterator<Item = &'a str>,
    backwards: bool,
) -> usize {
    let (mut a, mut b): (&[u8], &[u8]) = (&[], &[]);
    let mut same = 0;
    loop {
        if a.is_empty() {
            let Some(chunk) = left.next() else {
                return same;
            };
            a = chunk.as_bytes();
        }
        if b.is_empty() {
            let Some(chunk) = right.next() else {
                return same;
            };
            b = chunk.as_bytes();
        }
        let length = a.len().min(b.len());
        let (x, y) = if backwards {
            (&a[a.len() - length..], &b[b.len() - length..])
        } else {
            (&a[..length], &b[..length])
        };
        if x != y {
            let agreeing = if backwards {
                x.iter()
                    .rev()
                    .zip(y.iter().rev())
                    .take_while(|(p, q)| p == q)
                    .count()
            } else {
                x.iter().zip(y).take_while(|(p, q)| p == q).count()
            };
            return same + agreeing;
        }
        same += length;
        if backwards {
            a = &a[..a.len() - length];
            b = &b[..b.len() - length];
        } else {
            a = &a[length..];
            b = &b[length..];
        }
    }
}

/// The text of `line` of `rope`, without its line break.
fn line_text(rope: &Rope, line: usize) -> String {
    if line >= rope.len_lines() {
        return String::new();
    }
    let slice = rope.line(line);
    let breaks =
        crate::workbench::text_editor::text_document_model::trailing_line_break_chars(slice);
    slice.slice(..slice.len_chars() - breaks).to_string()
}

fn text_hash(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests;
