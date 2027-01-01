//! The data files a library names beside itself.
//!
//! A relative file follows the include chain, as `.include` does: a library
//! in a subfolder finds its Touchstone file, table or code-model data beside
//! it first, and beside the deck when there is none there. The engine keeps
//! to that rule when it reads a deck from its own files. A prepared run is
//! solved from its expanded text, which no longer says which file wrote a
//! line, so the expansion writes each such file as the deck's folder names
//! it.

use std::path::{Path, PathBuf};

use rspice_core::config::ExpressionDialect;
use rspice_core::netlist::{NetlistSourceLocation, strip_spice_inline_comment};

/// Rewrites the lines of a deck's included files as the expansion writes
/// them, in order.
pub(crate) struct LibraryFiles {
    deck_folder: Option<PathBuf>,
    /// Whether the card being written is one that reads files: an element or
    /// a model, but no directive, whose files a run writes.
    reads_files: bool,
}

impl LibraryFiles {
    /// For the deck at `deck`, whose folder a run reads relative files from.
    pub(crate) fn of(deck: &Path) -> Self {
        Self {
            deck_folder: deck.parent().map(Path::to_path_buf),
            reads_files: false,
        }
    }

    /// The line `text` that `origin` wrote with every file standing beside
    /// its library named from the deck's folder; `None` when it names none.
    pub(crate) fn line(&mut self, origin: &NetlistSourceLocation, text: &str) -> Option<String> {
        let (offset, code) = executable_portion(text);
        let card = code.trim_start();
        if card.is_empty() || card.starts_with('*') {
            return None;
        }
        if !card.starts_with('+') {
            let first = card.split_whitespace().next().unwrap_or_default();
            self.reads_files = !first.starts_with('.') || first.eq_ignore_ascii_case(".model");
        }
        let deck_folder = self.deck_folder.as_deref()?;
        let library_folder = origin.path.as_deref()?.parent()?;
        if !self.reads_files || library_folder == deck_folder {
            return None;
        }
        let mut line = String::new();
        let mut written = 0;
        let read = tokens(code);
        for assignment in read.windows(3) {
            let [Token::Word(name, _), Token::Equals, value] = assignment else {
                continue;
            };
            let (quoted, value, range) = match value {
                Token::Word(value, range) => (false, *value, range),
                Token::Quoted(value, range) => (true, *value, range),
                Token::Equals | Token::Punctuation => continue,
            };
            if !names_a_data_file(name) {
                continue;
            }
            let Some(found) = beside(library_folder, deck_folder, value) else {
                continue;
            };
            line.push_str(&text[written..offset + range.start]);
            if quoted {
                line.push_str(&found);
            } else {
                line.push('"');
                line.push_str(&found);
                line.push('"');
            }
            written = offset + range.end;
        }
        if written == 0 {
            return None;
        }
        line.push_str(&text[written..]);
        Some(line)
    }
}

/// Whether a card's parameter `name` names a file it reads.
pub(super) fn names_a_data_file(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with("file")
}

/// One token of a card.
pub(super) enum Token<'a> {
    /// A word, with the byte range it spans in its physical line.
    Word(&'a str, std::ops::Range<usize>),
    /// A quoted string: its text, and the byte range of the text.
    Quoted(&'a str, std::ops::Range<usize>),
    Equals,
    Punctuation,
}

/// The tokens of one physical line's executable portion.
pub(super) fn tokens(line: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut characters = line.char_indices().peekable();
    while let Some((start, character)) = characters.next() {
        match character {
            character if character.is_whitespace() => {}
            '=' => tokens.push(Token::Equals),
            '(' | ')' | ',' | '[' | ']' => tokens.push(Token::Punctuation),
            '"' | '\'' => {
                let text_start = start + 1;
                let end = characters
                    .by_ref()
                    .find(|&(_, next)| next == character)
                    .map_or(line.len(), |(index, _)| index);
                tokens.push(Token::Quoted(&line[text_start..end], text_start..end));
            }
            _ => {
                let mut end = line.len();
                while let Some(&(index, next)) = characters.peek() {
                    if next.is_whitespace() || "=(),[]\"'".contains(next) {
                        end = index;
                        break;
                    }
                    characters.next();
                }
                tokens.push(Token::Word(&line[start..end], start..end));
            }
        }
    }
    tokens
}

/// The executable portion of a physical line: what precedes its inline
/// comment, with the byte offset at which it starts.
pub(super) fn executable_portion(line: &str) -> (usize, &str) {
    let code = strip_spice_inline_comment(line, ExpressionDialect::Ngspice);
    let start = (code.as_ptr() as usize)
        .checked_sub(line.as_ptr() as usize)
        .filter(|start| start + code.len() <= line.len())
        .unwrap_or(0);
    (start, line.get(start..start + code.len()).unwrap_or(line))
}

/// The file `value` names beside a library in `library_folder`, as a deck in
/// `deck_folder` names it, when one stands there.
fn beside(library_folder: &Path, deck_folder: &Path, value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.starts_with('{') || Path::new(value).is_absolute() {
        return None;
    }
    let file = library_folder.join(value);
    if !library_folder.is_absolute() || !file.is_file() {
        return None;
    }
    let named = file.strip_prefix(deck_folder).unwrap_or(&file);
    let named = named.to_string_lossy();
    Some(
        named
            .strip_prefix(r"\\?\")
            .filter(|rest| !rest.starts_with("UNC"))
            .unwrap_or(&named)
            .replace('\\', "/"),
    )
}
