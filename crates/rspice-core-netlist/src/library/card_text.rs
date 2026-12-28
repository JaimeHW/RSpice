//! A `.model` or `.subckt` card read as text: what it writes, and where.
//!
//! The library reader builds its models and subcircuits from this, and a page
//! that shows a definition for editing reads the same cards here, with the
//! place of every value in the text. So a card shows what a run reads, and a
//! value is changed where it stands.

use std::collections::HashSet;
use std::ops::Range;

use super::extent::card_lines;
use super::manager::ModelType;
use super::parser::{
    is_subcircuit_optional_marker, is_subcircuit_params_marker, split_library_subcircuit_header,
};
use crate::netlist::lexer::parse_spice_value_complete;

/// One parameter a definition's text writes: `NAME=value`, `NAME value` or a
/// lone `NAME`, which a run reads as 1.
#[derive(Debug, Clone, PartialEq)]
pub struct WrittenParameter {
    /// The name as the text spells it.
    pub name: String,
    /// The value as the text writes it, quotes and braces included.
    pub text: String,
    /// The value, when the text is one number.
    pub value: Option<f64>,
    /// The bytes of the text the name and its value take.
    pub span: Range<usize>,
}

/// Something in a definition's text for which the library reader refuses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionProblem {
    /// The line of the text it stands on, from zero, and its bytes there.
    pub line: usize,
    pub columns: Range<usize>,
    /// The bytes of the text it takes.
    pub span: Range<usize>,
    pub message: String,
}

/// What the first card of a text declares.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WrittenDefinition {
    /// The name the card gives the definition; empty where it gives none.
    pub name: String,
    /// The bytes of the text the name takes.
    pub name_span: Range<usize>,
    /// The device type of a `.model` card, as the text spells it.
    pub spice_type: Option<String>,
    /// The `LEVEL` that chooses the device. A Verilog-A module's `LEVEL` is a
    /// parameter of the module and stands with the others.
    pub level: Option<u32>,
    /// The lines the card takes, from zero: its first line through its last
    /// `+` line, the comments between them included.
    pub lines: Range<usize>,
    pub parameters: Vec<WrittenParameter>,
    pub problems: Vec<DefinitionProblem>,
    /// Where in the text one more parameter goes: before the bracket that
    /// closes the card's own list, else after the card's last word.
    pub end: usize,
}

/// Read the first card of `text`, past the blank and comment lines above it:
/// a `.model` card, or the header of a `.subckt` block when `subcircuit`.
#[must_use]
pub fn written_definition(text: &str, subcircuit: bool) -> WrittenDefinition {
    let joined = JoinedCard::first_of(text);
    let read = if subcircuit {
        subcircuit_card(&joined.text)
    } else {
        model_card(&joined.text)
    };
    let span = |part: &str| {
        let start = offset_in(&joined.text, part);
        joined.place(start)..joined.place(start + part.len())
    };
    let mut problems = read
        .problems
        .into_iter()
        .map(|problem| joined.problem(span(problem.at), problem.message))
        .collect::<Vec<_>>();
    if subcircuit {
        // The library leaves such a parameter out, and a run cannot read it.
        problems.extend(
            read.parameters
                .iter()
                .filter(|parameter| parameter.text.is_empty())
                .map(|parameter| {
                    joined.problem(
                        span(parameter.name).start..span(parameter.text).end,
                        format!(".subckt parameter '{}' has an empty value", parameter.name),
                    )
                }),
        );
    }
    WrittenDefinition {
        name: read.name.to_owned(),
        name_span: if read.name.is_empty() {
            0..0
        } else {
            span(read.name)
        },
        spice_type: (!read.spice_type.is_empty()).then(|| read.spice_type.to_owned()),
        level: read.level,
        parameters: read
            .parameters
            .iter()
            .filter(|parameter| {
                subcircuit || read.names_a_module || !parameter.name.eq_ignore_ascii_case("level")
            })
            .map(|parameter| WrittenParameter {
                name: parameter.name.to_owned(),
                text: if parameter.flag {
                    "1".to_owned()
                } else {
                    parameter.text.to_owned()
                },
                value: parameter.number,
                span: span(parameter.name).start..span(parameter.text).end,
            })
            .collect(),
        problems,
        end: joined.place(read.end),
        lines: joined.lines,
    }
}

/// A card's text with its `+` lines joined to it, and where each piece of it
/// stands in the text it was read from.
struct JoinedCard<'a> {
    source: &'a str,
    text: String,
    /// Where each piece starts in the joined text and in the source.
    pieces: Vec<(usize, usize)>,
    lines: Range<usize>,
}

impl<'a> JoinedCard<'a> {
    fn first_of(source: &'a str) -> Self {
        let lines = source.lines().collect::<Vec<_>>();
        let first = lines
            .iter()
            .position(|line| !code_of(line).is_empty())
            .unwrap_or(0);
        let mut card = Self {
            source,
            text: String::new(),
            pieces: Vec::new(),
            lines: if lines.is_empty() {
                0..0
            } else {
                card_lines(&lines, first)
            },
        };
        for line in &lines[card.lines.clone()] {
            let code = code_of(line);
            let code = if card.text.is_empty() {
                code
            } else {
                continuation(code)
            };
            if code.is_empty() {
                continue;
            }
            if !card.text.is_empty() {
                card.text.push(' ');
            }
            card.pieces.push((card.text.len(), offset_in(source, code)));
            card.text.push_str(code);
        }
        card
    }

    /// Where in the source the byte `at` of the joined text stands.
    fn place(&self, at: usize) -> usize {
        self.pieces
            .iter()
            .rev()
            .find(|(joined, _)| *joined <= at)
            .map_or(0, |(joined, source)| source + (at - joined))
    }

    /// A problem at `span` of the source, marked to the end of its first line
    /// where it runs over more than one.
    fn problem(&self, span: Range<usize>, message: String) -> DefinitionProblem {
        let line_start = self.source[..span.start]
            .rfind('\n')
            .map_or(0, |newline| newline + 1);
        let line_end = self.source[span.start..]
            .find(['\r', '\n'])
            .map_or(self.source.len(), |found| span.start + found);
        DefinitionProblem {
            line: self.source[..line_start].matches('\n').count(),
            columns: span.start - line_start..span.end.min(line_end) - line_start,
            span,
            message,
        }
    }
}

/// A line's text without its comment and the space around it: nothing for a
/// comment line.
pub(super) fn code_of(line: &str) -> &str {
    if line.trim_start().starts_with('*') {
        &line[..0]
    } else {
        crate::netlist::strip_semicolon_comment(line).trim()
    }
}

/// What a `+` line's `code` adds to the card above it.
pub(super) fn continuation(code: &str) -> &str {
    code.trim_start_matches('+').trim()
}

/// Where `part`, a piece of `whole`, starts in it.
fn offset_in(whole: &str, part: &str) -> usize {
    (part.as_ptr() as usize)
        .checked_sub(whole.as_ptr() as usize)
        .filter(|offset| offset + part.len() <= whole.len())
        .unwrap_or(whole.len())
}

/// A card's parameter, its name and its value pieces of the card's text.
pub(super) struct CardParameter<'a> {
    pub(super) name: &'a str,
    pub(super) text: &'a str,
    pub(super) number: Option<f64>,
    /// Written as a name alone.
    flag: bool,
}

/// What a card is refused for, and the piece of its text that says it.
pub(super) struct CardProblem<'a> {
    at: &'a str,
    pub(super) message: String,
}

/// One card's text, taken apart. The first problem is the one the library
/// reader refuses the card with; reading goes on past it, so that the rest of
/// a card being typed is still read.
#[derive(Default)]
pub(super) struct CardText<'a> {
    pub(super) name: &'a str,
    pub(super) spice_type: &'a str,
    /// The type names no device family, so it is a Verilog-A module's.
    names_a_module: bool,
    pub(super) level: Option<u32>,
    pub(super) pins: Vec<&'a str>,
    pub(super) optional_pins: Vec<(String, String)>,
    pub(super) parameters: Vec<CardParameter<'a>>,
    pub(super) problems: Vec<CardProblem<'a>>,
    end: usize,
}

impl<'a> CardText<'a> {
    fn problem(&mut self, at: &'a str, message: impl Into<String>) {
        self.problems.push(CardProblem {
            at,
            message: message.into(),
        });
    }
}

/// The number `text` is, by the deck's own grammar.
///
/// A `.lib` body is ordinary SPICE: ngspice splices the referenced section
/// into the deck (`expand_section_references` in `inpcom.c`) and evaluates
/// its cards with the same `INPevaluate` as every other line, so there is no
/// library number dialect to honour and this must not invent one. Two rules
/// stand on top of the netlist lexer's:
///
/// * The text must be a number whole. A card's value that is not a number is
///   a *string* parameter, and the deck rule of ignoring trailing letters
///   after a valid suffix would read a model name such as `2N2222` as `2e-9`
///   rather than leaving it a string.
/// * The result must be finite, so an overflowing literal stays a string
///   instead of becoming an infinite model parameter.
#[must_use]
pub fn card_value(text: &str) -> Option<f64> {
    parse_spice_value_complete(text)
        .ok()
        .filter(|value| value.is_finite())
}

/// The text after one complete, case-insensitive directive word. Prefix
/// lookalikes are intentionally not accepted.
pub(super) fn directive_rest<'a>(line: &'a str, directive: &str) -> Option<&'a str> {
    let line = line.trim();
    let token_end = line.find(char::is_whitespace).unwrap_or(line.len());
    line[..token_end]
        .eq_ignore_ascii_case(directive)
        .then(|| line[token_end..].trim())
}

/// Take a `.model name type (param1=val1 param2 val2 flag ...)` card apart,
/// its brackets there or not.
pub(super) fn model_card(line: &str) -> CardText<'_> {
    let mut card = CardText {
        end: line.trim_end().len(),
        ..CardText::default()
    };
    let Some(rest) = directive_rest(line, ".model") else {
        card.problem(line, "Expected a .model directive");
        return card;
    };
    let name_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    card.name = &rest[..name_end];
    if card.name.is_empty() {
        card.problem(line, ".model declaration is missing its model name");
        return card;
    }
    let after_name = rest[name_end..].trim_start();
    let type_end = after_name
        .find(|character: char| character.is_whitespace() || character == '(')
        .unwrap_or(after_name.len());
    let spice_type = &after_name[..type_end];
    if spice_type.is_empty() {
        let message = format!(".model '{}' is missing its device model type", card.name);
        card.problem(line, message);
        return card;
    }
    if spice_type
        .chars()
        .any(|character| character.is_control() || matches!(character, '=' | ',' | ')' | '{' | '}'))
    {
        let message = format!(
            ".model '{}' has an invalid device model type '{spice_type}'",
            card.name
        );
        card.problem(spice_type, message);
        return card;
    }
    card.spice_type = spice_type;
    card.names_a_module = ModelType::from_spice_type(spice_type) == ModelType::Other;

    let written = after_name[type_end..].trim();
    let list = if written.starts_with('(') {
        bracketed_list(line, written, &mut card)
    } else {
        written
    };
    model_parameters(list, &mut card);
    if !card.names_a_module {
        read_level(&mut card);
    }
    card
}

/// The device's `LEVEL`, a whole number. A type that names no device family
/// is a Verilog-A module's, and `LEVEL` there is a parameter of the module:
/// IHP SG13G2's PSP 103 cards set `level = 103.60`.
fn read_level(card: &mut CardText<'_>) {
    let Some(written) = card
        .parameters
        .iter()
        .rfind(|parameter| parameter.name.eq_ignore_ascii_case("level"))
    else {
        return;
    };
    // One with no value is refused for that already.
    if written.text.is_empty() && !written.flag {
        return;
    }
    let (at, number) = (written.text, written.number);
    match number {
        Some(level) if level >= 0.0 && level.fract() == 0.0 && level <= f64::from(u32::MAX) => {
            card.level = Some(level as u32);
        }
        Some(_) => {
            let message = format!(
                ".model '{}' LEVEL must be a non-negative integer in the u32 range",
                card.name
            );
            card.problem(at, message);
        }
        None => {
            let message = format!(
                ".model '{}' LEVEL must be a non-negative integer",
                card.name
            );
            card.problem(at, message);
        }
    }
}

/// The parameters inside the one complete pair of brackets `written`, a part
/// of the card `line`, stands in.
fn bracketed_list<'a>(line: &'a str, written: &'a str, card: &mut CardText<'a>) -> &'a str {
    debug_assert!(written.starts_with('('));
    let mut quote = None;
    let mut paren_depth = 0usize;
    let mut brace_depth = 0usize;
    for (index, character) in written.char_indices() {
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            continue;
        }
        match character {
            '\'' | '"' => quote = Some(character),
            '{' => brace_depth += 1,
            '}' if brace_depth == 0 => {
                card.problem(
                    &written[index..=index],
                    "Unexpected '}' in .model parameter list",
                );
                return &written[1..index];
            }
            '}' => brace_depth -= 1,
            '(' if brace_depth == 0 => paren_depth += 1,
            ')' if brace_depth == 0 => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    card.end = offset_in(line, &written[index..]);
                    let after = written[index + 1..].trim();
                    if !after.is_empty() {
                        card.problem(
                            after,
                            "Unexpected content after the closing .model parameter list",
                        );
                    }
                    return &written[1..index];
                }
            }
            _ => {}
        }
    }
    card.problem(
        &written[..1],
        if quote.is_some() {
            "Unterminated quoted value in .model parameter list"
        } else if brace_depth != 0 {
            "Unterminated braced value in .model parameter list"
        } else {
            "Unterminated parenthesized .model parameter list"
        },
    );
    &written[1..]
}

/// Read a `.model` card's parameters into `card` without losing quoted
/// strings, braced expressions, nested function calls, or space around `=`.
fn model_parameters<'a>(list: &'a str, card: &mut CardText<'a>) {
    let bytes = list.as_bytes();
    let separates = |byte: u8| byte.is_ascii_whitespace() || byte == b',';
    let past_space = |mut index: usize| {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        index
    };
    let mut index = 0usize;
    let mut declared = HashSet::new();
    while index < bytes.len() {
        if separates(bytes[index]) {
            index += 1;
            continue;
        }
        let name_start = index;
        while index < bytes.len() && !separates(bytes[index]) && bytes[index] != b'=' {
            index += 1;
        }
        let name = &list[name_start..index];
        let name_end = index;
        let named = !name.is_empty()
            && name.chars().enumerate().all(|(position, character)| {
                (position > 0 && character.is_ascii_digit())
                    || character.is_ascii_alphabetic()
                    || matches!(character, '_' | '.' | '$')
            });
        if !named {
            card.problem(
                &list[name_start..name_end.max(name_start + 1)],
                format!("Invalid .model parameter name '{name}'"),
            );
        }
        index = past_space(index);
        let parameter = if index == bytes.len() || bytes[index] != b'=' {
            // A card may also write `NAME VALUE` (`BF 20`) or a bare flag
            // (`VDMOS(... pchan)`). A run's parser reads a number after the
            // name as its value and a lone name as 1, so the library reads
            // them the same way.
            let token_end = list[index..]
                .find(|character: char| character.is_ascii_whitespace() || character == ',')
                .map_or(list.len(), |offset| index + offset);
            let number = card_value(&list[index..token_end]);
            let value = if number.is_some() {
                index..token_end
            } else {
                name_end..name_end
            };
            index = value.end;
            CardParameter {
                name,
                text: &list[value],
                number: number.or(Some(1.0)),
                flag: number.is_none(),
            }
        } else {
            let equals = index;
            index = past_space(index + 1);
            if index == bytes.len() || bytes[index] == b',' {
                if named {
                    card.problem(
                        &list[name_start..=equals],
                        format!(".model parameter '{name}' has an empty value"),
                    );
                    declared.insert(name.to_ascii_lowercase());
                    card.parameters.push(CardParameter {
                        name,
                        text: &list[equals + 1..equals + 1],
                        number: None,
                        flag: false,
                    });
                }
                continue;
            }
            let start = index;
            index = match value_end(list, start, name) {
                Ok(end) => end,
                Err((resume, message)) => {
                    card.problem(&list[start..resume], message);
                    index = resume;
                    continue;
                }
            };
            let text = &list[start..index];
            CardParameter {
                name,
                text,
                number: card_value(text),
                flag: false,
            }
        };
        if !named {
            continue;
        }
        // `LEVEL` may repeat, and the last one wins.
        let key = name.to_ascii_lowercase();
        if key == "level" || declared.insert(key.clone()) {
            card.parameters.push(parameter);
        } else {
            card.problem(
                name,
                format!(
                    ".model parameter '{key}' is declared more than once (parameter names are case-insensitive)"
                ),
            );
        }
    }
}

/// Where the value of `name` that starts at `start` of `list` ends, or why it
/// is none and where reading goes on.
fn value_end(list: &str, start: usize, name: &str) -> Result<usize, (usize, String)> {
    let bytes = list.as_bytes();
    let next_word = |from: usize| {
        list[from..]
            .find(|character: char| character.is_ascii_whitespace())
            .map_or(list.len(), |offset| from + offset)
    };
    let mut quote = None;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut index = start;
    while index < bytes.len() {
        let character = bytes[index];
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            index += 1;
            continue;
        }
        match character {
            b'\'' | b'"' => quote = Some(character),
            b'{' => brace_depth += 1,
            b'}' if brace_depth == 0 => {
                return Err((
                    next_word(index),
                    format!("Unexpected '}}' in value for .model parameter '{name}'"),
                ));
            }
            b'}' => brace_depth -= 1,
            b'(' => paren_depth += 1,
            b')' if paren_depth == 0 => {
                return Err((
                    next_word(index),
                    format!("Unexpected ')' in value for .model parameter '{name}'"),
                ));
            }
            b')' => paren_depth -= 1,
            separator
                if (separator == b',' || separator.is_ascii_whitespace())
                    && brace_depth == 0
                    && paren_depth == 0 =>
            {
                break;
            }
            _ => {}
        }
        index += 1;
    }
    let open = if quote.is_some() {
        "quoted"
    } else if brace_depth != 0 {
        "braced"
    } else if paren_depth != 0 {
        "parenthesized"
    } else {
        return Ok(index);
    };
    Err((
        list.len(),
        format!("Unterminated {open} value for .model parameter '{name}'"),
    ))
}

/// Take a `.subckt name pin1 pin2 ... [param1=val1 ...]` header apart.
pub(super) fn subcircuit_card(line: &str) -> CardText<'_> {
    let mut card = CardText {
        end: line.trim_end().len(),
        ..CardText::default()
    };
    if let Err(message) = read_subcircuit_card(line, &mut card) {
        card.problem(line, message);
    }
    card
}

fn read_subcircuit_card<'a>(line: &'a str, card: &mut CardText<'a>) -> Result<(), String> {
    let rest =
        directive_rest(line, ".subckt").ok_or_else(|| "Expected a .subckt directive".to_owned())?;
    let header =
        split_library_subcircuit_header(rest).map_err(|message| format!(".subckt {message}"))?;
    let name = header.name;
    card.name = name;
    if header.parenthesized_ports.is_none() && header.tail.is_empty() {
        return Err(format!(".subckt '{name}' is missing its formal-port list"));
    }
    let fields = header_fields(header.tail);
    let mut index = 0;
    if let Some(formals) = header.parenthesized_ports {
        for field in header_fields(formals) {
            if is_subcircuit_params_marker(field)
                || is_subcircuit_optional_marker(field)
                || field.contains(['=', '(', ')'])
            {
                return Err(format!(
                    ".subckt '{name}' parenthesized formal-port list may contain only ports"
                ));
            }
            card.pins.push(field);
        }
    } else {
        while let Some(field) = fields.get(index).copied() {
            if is_subcircuit_params_marker(field)
                || is_subcircuit_optional_marker(field)
                || field.contains('=')
                || fields.get(index + 1) == Some(&"=")
            {
                break;
            }
            if field.contains(['(', ')']) {
                return Err(format!(
                    ".subckt '{name}' parentheses around formal ports must form one balanced outer pair"
                ));
            }
            card.pins.push(field);
            index += 1;
        }
    }
    while let Some(field) = fields.get(index).copied() {
        if is_subcircuit_params_marker(field) {
            index += 1;
            continue;
        }
        if is_subcircuit_optional_marker(field) {
            index += 1;
            // The deck parser's reading, so a catalog part's optional pins
            // are the ones a deck instantiating it binds.
            crate::netlist::read_subckt_optional_ports(
                &fields,
                &mut index,
                crate::config::ExpressionDialect::Ngspice,
                &mut card.optional_pins,
            )
            .map_err(|message| format!(".subckt '{name}': {message}"))?;
            continue;
        }
        let assigned = assignment(&fields, &mut index);
        if let Some((key, value)) = assigned.filter(|(key, _)| !key.is_empty()) {
            card.parameters.push(CardParameter {
                name: key,
                text: value,
                number: card_value(value),
                flag: false,
            });
        }
    }
    Ok(())
}

/// The `name = value` pair that starts at `index` of a header's or a
/// `.param` card's fields, however it is spaced, and past it. None for a word
/// that starts none.
pub(super) fn assignment<'a>(fields: &[&'a str], index: &mut usize) -> Option<(&'a str, &'a str)> {
    let field = fields[*index];
    *index += 1;
    let nothing = |after: &'a str| &after[after.len()..];
    if let Some((key, value)) = field.split_once('=') {
        if value.is_empty()
            && let Some(next) = fields.get(*index)
        {
            *index += 1;
            return Some((key.trim(), next.trim()));
        }
        return Some((key.trim(), value.trim()));
    }
    if fields.get(*index) == Some(&"=") {
        let equals = fields[*index];
        *index += 1;
        let value = fields.get(*index).copied();
        *index += usize::from(value.is_some());
        return Some((
            field.trim(),
            value.unwrap_or_else(|| nothing(equals)).trim(),
        ));
    }
    None
}

/// Split one joined `.SUBCKT` header while keeping quoted, braced, and
/// parenthesized parameter expressions intact.
pub(super) fn header_fields(header: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = None;
    let mut quote = None;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    for (at, character) in header.char_indices() {
        // A quote runs to the next of its kind, as the deck lexer reads it; a
        // backslash inside one is text.
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            continue;
        }
        if (character.is_whitespace() || character == ',') && brace_depth == 0 && paren_depth == 0 {
            fields.extend(start.take().map(|start: usize| &header[start..at]));
            continue;
        }
        start.get_or_insert(at);
        match character {
            '\'' | '"' => quote = Some(character),
            '{' => brace_depth += 1,
            '}' => brace_depth = brace_depth.saturating_sub(1),
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            _ => {}
        }
    }
    fields.extend(start.map(|start| &header[start..]));
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every parameter of `read`, its value, and what of `text` it takes.
    fn parameters<'a>(
        text: &'a str,
        read: &'a WrittenDefinition,
    ) -> Vec<(&'a str, &'a str, Option<f64>, &'a str)> {
        read.parameters
            .iter()
            .map(|parameter| {
                (
                    parameter.name.as_str(),
                    parameter.text.as_str(),
                    parameter.value,
                    &text[parameter.span.clone()],
                )
            })
            .collect()
    }

    #[test]
    fn a_card_is_read_with_the_place_of_every_value() {
        let text = "* from the 2023 data sheet\r\n\r\n\
                    .model MP pmos(Rg=3 Vto = -2.5 pchan ; a flag\r\n\
                    * the next line\r\n\
                    + BF 20 version=4.8.2 mfg=\"A B\" vth={0.7 +\r\n\
                    + dvt} level=1) ; end\r\n";
        let read = written_definition(text, false);
        assert_eq!(read.problems, []);
        assert_eq!(read.name, "MP");
        assert_eq!(&text[read.name_span.clone()], "MP");
        assert_eq!(read.spice_type.as_deref(), Some("pmos"));
        assert_eq!(read.level, Some(1));
        assert_eq!(read.lines, 2..6);
        assert_eq!(
            parameters(text, &read),
            [
                ("Rg", "3", Some(3.0), "Rg=3"),
                ("Vto", "-2.5", Some(-2.5), "Vto = -2.5"),
                ("pchan", "1", Some(1.0), "pchan"),
                ("BF", "20", Some(20.0), "BF 20"),
                ("version", "4.8.2", None, "version=4.8.2"),
                ("mfg", "\"A B\"", None, "mfg=\"A B\""),
                ("vth", "{0.7 + dvt}", None, "vth={0.7 +\r\n+ dvt}"),
            ]
        );
        assert_eq!(&text[read.end..], ") ; end\r\n");
    }

    #[test]
    fn one_more_parameter_goes_at_the_end_of_the_card_itself() {
        for (text, before) in [
            (".model D1 D(IS=1n) ; fast (diode)", ".model D1 D(IS=1n"),
            (".model D1 D IS=1n ; fast", ".model D1 D IS=1n"),
            (
                ".model D1 D(IS=1n)\n* a note (of mine)\n",
                ".model D1 D(IS=1n",
            ),
            (".model D1 D RS={a*(b+1)}", ".model D1 D RS={a*(b+1)}"),
            (".model D1 D", ".model D1 D"),
            (".model D1 D(\n+ IS=1n\n+ )", ".model D1 D(\n+ IS=1n\n+ "),
        ] {
            let read = written_definition(text, false);
            assert_eq!(read.problems, [], "{text}");
            assert_eq!(&text[..read.end], before, "{text}");
        }
    }

    /// The first problem is the library reader's own refusal, and the rest of
    /// the card is read past it.
    #[test]
    fn a_problem_stands_where_it_is_and_the_card_is_read_past_it() {
        let text = ".model Q1 NPN(BF=\n+ , IS=1f 2X=3 bf=20 RB=1)";
        let read = written_definition(text, false);
        let problems = read
            .problems
            .iter()
            .map(|problem| (problem.line, &text[problem.span.clone()]))
            .collect::<Vec<_>>();
        assert_eq!(problems, [(0, "BF="), (1, "2X"), (1, "bf")]);
        assert_eq!(read.problems[1].columns, 10..12);
        assert_eq!(
            read.problems[0].message,
            ".model parameter 'BF' has an empty value"
        );
        assert_eq!(
            read.parameters
                .iter()
                .map(|parameter| (parameter.name.as_str(), parameter.value))
                .collect::<Vec<_>>(),
            [("BF", None), ("IS", Some(1e-15)), ("RB", Some(1.0))]
        );
        let untyped = written_definition(".model Q1", false);
        assert_eq!(
            untyped.problems[0].message,
            ".model 'Q1' is missing its device model type"
        );
    }

    #[test]
    fn a_subcircuits_header_is_read_past_the_comments_in_it() {
        let text = "* an amplifier\n.subckt AMP IN OUT\n* gain first\n\
                    + PARAMS: GAIN = 10 GBW=1meg ; hertz\n\n+ VOS={GAIN * 1u}\n\
                    E1 OUT 0 IN 0 {GAIN}\n.ends AMP\n";
        let read = written_definition(text, true);
        assert_eq!(read.problems, []);
        assert_eq!((read.name.as_str(), read.lines.clone()), ("AMP", 1..6));
        assert_eq!(
            parameters(text, &read),
            [
                ("GAIN", "10", Some(10.0), "GAIN = 10"),
                ("GBW", "1meg", Some(1e6), "GBW=1meg"),
                ("VOS", "{GAIN * 1u}", None, "VOS={GAIN * 1u}"),
            ]
        );
    }
}
