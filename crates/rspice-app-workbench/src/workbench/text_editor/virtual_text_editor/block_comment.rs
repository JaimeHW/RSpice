//! Toggle block comment: each selection, or with nothing selected the
//! written part of the caret's line, is wrapped in `/* … */`, or has the
//! markers that wrap it taken away, as one undo step. Only a language that
//! writes block comments (Verilog-A, and Spectre) has the command.

use std::ops::Range;

use super::super::text_document_model::{TextDocumentModel, TextSelection};
use super::super::text_editor_commands::EditorSyntax;

const OPEN: &str = "/*";
const CLOSE: &str = "*/";

/// One change to the text: the characters `range` become `text`.
struct Change {
    range: Range<usize>,
    text: &'static str,
    /// The change puts in a closing marker, which stays after a caret
    /// standing where it goes.
    closes: bool,
}

/// Comment or uncomment each selection of `model` as one undo step. Returns
/// whether the text changed.
pub(super) fn toggle(model: &mut TextDocumentModel, syntax: EditorSyntax) -> bool {
    if !syntax.writes_block_comments() {
        return false;
    }
    let selections = model.selections().to_vec();
    let mut changes = Vec::new();
    for selection in &selections {
        let target = target_of(model, *selection);
        changes.extend(changes_for(model, target));
    }
    changes.sort_by_key(|change| (change.range.start, change.range.end));
    // Two selections on one line would comment it twice: the first wins.
    let mut kept: Vec<Change> = Vec::with_capacity(changes.len());
    for change in changes {
        if kept
            .last()
            .is_none_or(|last| last.range.end <= change.range.start || last.range == change.range)
        {
            kept.push(change);
        }
    }
    let (Some(first), Some(last)) = (kept.first(), kept.last()) else {
        return false;
    };
    let window = first.range.start..last.range.end;
    let mut replacement = String::new();
    let mut at = window.start;
    for change in &kept {
        replacement.push_str(&model.text_range(at..change.range.start));
        replacement.push_str(change.text);
        at = change.range.end;
    }
    let mapped = selections
        .iter()
        .map(|selection| {
            let range = selection.range();
            let start = map(range.start, &kept, true);
            let end = if range.is_empty() {
                start
            } else {
                map(range.end, &kept, false)
            };
            if selection.anchor <= selection.cursor {
                TextSelection {
                    anchor: start,
                    cursor: end,
                }
            } else {
                TextSelection {
                    anchor: end,
                    cursor: start,
                }
            }
        })
        .collect();
    model.replace_range_transaction(window, &replacement, mapped)
}

/// What a selection comments: what it selects, or with nothing selected the
/// caret line's text from its first to its last written character. A
/// selection of whole lines comments their text: it starts at its first
/// line's first written character when it starts in that line's
/// indentation, and ends at the end of the line before a line it ends at
/// the start of.
fn target_of(model: &TextDocumentModel, selection: TextSelection) -> Range<usize> {
    let range = selection.range();
    if !range.is_empty() {
        let (first, start_column) = model.line_column_for_char(range.start);
        let (last, end_column) = model.line_column_for_char(range.end);
        let end = match model.line_content_char_range(last.saturating_sub(1)) {
            Some(previous) if end_column == 0 && last > first => previous.end,
            _ => range.end,
        };
        let start = model
            .line_content_char_range(first)
            .map(|content| {
                let written = model
                    .text_range(content.clone())
                    .chars()
                    .take_while(|character| character.is_whitespace())
                    .count();
                if start_column <= written {
                    content.start + written
                } else {
                    range.start
                }
            })
            .unwrap_or(range.start);
        return if start < end { start..end } else { range };
    }
    let line = model.line_column_for_char(range.start).0;
    let Some(content) = model.line_content_char_range(line) else {
        return range;
    };
    let text = model.text_range(content.clone());
    let leading = text
        .chars()
        .take_while(|character| character.is_whitespace())
        .count();
    let trailing = text
        .chars()
        .rev()
        .take_while(|character| character.is_whitespace())
        .count();
    let length = text.chars().count();
    if leading == length {
        return range;
    }
    content.start + leading..content.end - trailing
}

/// The changes that comment `target`, or take away the comment that wraps
/// it: markers at its own ends, or just outside them.
fn changes_for(model: &TextDocumentModel, target: Range<usize>) -> Vec<Change> {
    let text = model.text_range(target.clone());
    let inner_start = text
        .chars()
        .take_while(|character| character.is_whitespace())
        .count();
    let inner_end = text.chars().count()
        - text
            .chars()
            .rev()
            .take_while(|character| character.is_whitespace())
            .count();
    let trimmed = model.text_range(target.start + inner_start..target.start + inner_end);
    if trimmed.len() >= OPEN.len() + CLOSE.len()
        && trimmed.starts_with(OPEN)
        && trimmed.ends_with(CLOSE)
    {
        let open = target.start + inner_start;
        let close = target.start + inner_end - CLOSE.len();
        return uncomment(model, open, close);
    }
    // Inside a comment's markers: `/* ` before the target and ` */` after.
    let before = model.text_range(target.start.saturating_sub(OPEN.len() + 1)..target.start);
    let after_end = (target.end + CLOSE.len() + 1).min(model.len_chars());
    let after = model.text_range(target.end..after_end);
    let before = before.trim_end();
    let after = after.trim_start();
    if before.ends_with(OPEN) && after.starts_with(CLOSE) {
        let open = target.start
            - model
                .text_range(target.start.saturating_sub(OPEN.len() + 1)..target.start)
                .chars()
                .rev()
                .position(|character| character == '*')
                .map_or(OPEN.len(), |at| at + OPEN.len());
        let close = target.end
            + model
                .text_range(target.end..after_end)
                .chars()
                .position(|character| character == '*')
                .unwrap_or(0);
        return uncomment(model, open, close);
    }
    vec![
        Change {
            range: target.start..target.start,
            text: "/* ",
            closes: false,
        },
        Change {
            range: target.end..target.end,
            text: " */",
            closes: true,
        },
    ]
}

/// The changes that take away the markers at `open` and `close`, with the
/// one space inside each that commenting put there.
fn uncomment(model: &TextDocumentModel, open: usize, close: usize) -> Vec<Change> {
    let mut opening = open..open + OPEN.len();
    if model.char_at(opening.end) == Some(' ') && opening.end < close {
        opening.end += 1;
    }
    let mut closing = close..close + CLOSE.len();
    if closing.start > opening.end && model.char_at(closing.start - 1) == Some(' ') {
        closing.start -= 1;
    }
    vec![
        Change {
            range: opening,
            text: "",
            closes: false,
        },
        Change {
            range: closing,
            text: "",
            closes: true,
        },
    ]
}

/// Where `position` is once `changes` are made. A position where an
/// opening marker is put in goes after it when it starts a selection or is
/// a caret, and one where a closing marker is put in stays before it; a
/// position in text taken out goes to where that text was.
fn map(position: usize, changes: &[Change], starts: bool) -> usize {
    let mut shift = 0isize;
    for change in changes {
        let added = change.text.chars().count() as isize - change.range.len() as isize;
        let past = if change.range.is_empty() {
            position > change.range.start
                || (position == change.range.start && starts && !change.closes)
        } else {
            position >= change.range.end
        };
        if past {
            shift += added;
        } else if position > change.range.start {
            return change.range.start.saturating_add_signed(shift);
        }
    }
    position.saturating_add_signed(shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `marked` with its selection, `[` to `]` or a caret `|`, toggled once,
    /// written back the same way.
    fn toggled(marked: &str, syntax: EditorSyntax) -> String {
        let (text, selection) = read_marked(marked);
        let mut model = TextDocumentModel::from_source(&text);
        model.set_selections(vec![selection]);
        toggle(&mut model, syntax);
        write_marked(&model)
    }

    fn read_marked(marked: &str) -> (String, TextSelection) {
        let mut text = String::new();
        let (mut anchor, mut cursor) = (0, 0);
        for character in marked.chars() {
            let at = text.chars().count();
            match character {
                '[' => anchor = at,
                ']' => cursor = at,
                '|' => (anchor, cursor) = (at, at),
                _ => text.push(character),
            }
        }
        (text, TextSelection { anchor, cursor })
    }

    fn write_marked(model: &TextDocumentModel) -> String {
        let selection = model.selections()[0];
        let range = selection.range();
        let mut out = String::new();
        for (index, character) in model.to_source().chars().enumerate() {
            if range.is_empty() && index == range.start {
                out.push('|');
            } else if !range.is_empty() && index == range.start {
                out.push('[');
            } else if !range.is_empty() && index == range.end {
                out.push(']');
            }
            out.push(character);
        }
        let length = model.len_chars();
        if range.is_empty() && range.start == length {
            out.push('|');
        } else if !range.is_empty() && range.end == length {
            out.push(']');
        }
        out
    }

    #[test]
    fn a_selection_is_wrapped_and_unwrapped() {
        let commented = toggled("x = [a + b];\n", EditorSyntax::VerilogA);
        assert_eq!(commented, "x = /* [a + b] */;\n");
        assert_eq!(
            toggled("x = /* [a + b] */;\n", EditorSyntax::VerilogA),
            "x = [a + b];\n"
        );
        assert_eq!(
            toggled("x = [/* a + b */];\n", EditorSyntax::VerilogA),
            "x = [a + b];\n"
        );
    }

    #[test]
    fn a_caret_comments_its_lines_written_text_and_back() {
        let commented = toggled("  x = a|;  \ny;\n", EditorSyntax::VerilogA);
        assert_eq!(commented, "  /* x = a|; */  \ny;\n");
        assert_eq!(
            toggled("  /* x = a|; */  \ny;\n", EditorSyntax::VerilogA),
            "  x = a|;  \ny;\n"
        );
        assert_eq!(toggled("|\n", EditorSyntax::VerilogA), "/* | */\n");
    }

    #[test]
    fn several_lines_are_one_comment_and_one_undo_step() {
        let text = "a;\nb;\n";
        let mut model = TextDocumentModel::from_source(text);
        model.set_selections(vec![TextSelection {
            anchor: 0,
            cursor: 5,
        }]);
        assert!(toggle(&mut model, EditorSyntax::Spectre));
        assert_eq!(model.to_source(), "/* a;\nb; */\n");
        assert!(model.undo());
        assert_eq!(model.to_source(), text);
    }

    /// Whole lines selected from the start of one to the start of another
    /// are commented from their first written character to the end of the
    /// last of them, not into the indentation and the line after.
    #[test]
    fn whole_lines_are_commented_from_their_text_to_their_end() {
        let text = "begin\n  a = 1;\n  b = 2;\n  c = 3;\n";
        let mut model = TextDocumentModel::from_source(text);
        let second = text.find("  a").expect("the second line");
        let fourth = text.find("  c").expect("the fourth line");
        model.set_selections(vec![TextSelection {
            anchor: second,
            cursor: fourth,
        }]);
        assert!(toggle(&mut model, EditorSyntax::VerilogA));
        assert_eq!(
            model.to_source(),
            "begin\n  /* a = 1;\n  b = 2; */\n  c = 3;\n"
        );
        assert!(toggle(&mut model, EditorSyntax::VerilogA));
        assert_eq!(model.to_source(), text);
    }

    #[test]
    fn a_language_without_block_comments_is_left_alone() {
        assert_eq!(
            toggled("[R1 a b 1k]\n", EditorSyntax::Spice),
            "[R1 a b 1k]\n"
        );
        assert_eq!(toggled("[a = 1]\n", EditorSyntax::Toml), "[a = 1]\n");
    }
}
