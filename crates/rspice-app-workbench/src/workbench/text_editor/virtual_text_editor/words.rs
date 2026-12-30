//! What a word of the text is: what a double click selects, and what the
//! keys that move or delete by word cross.
//!
//! In a deck a number is one word however it is written, `4.7k`, `1e-9` or
//! `-3.3`, and a double click takes a name with its dots, `X1.R2`. Moving by
//! word stops at a name's dots, so one part of it can be typed anew. In any
//! other text a word is letters, digits, `_` and `$`.

use super::*;

/// The rule a text's words follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Words {
    /// Letters, digits, `_` and `$`.
    Plain,
    /// A deck's numbers and dotted names as well.
    Deck,
}

impl Words {
    pub(super) const fn of(syntax: EditorSyntax) -> Self {
        match syntax {
            EditorSyntax::Spice | EditorSyntax::Spectre => Self::Deck,
            EditorSyntax::VerilogA | EditorSyntax::Toml => Self::Plain,
        }
    }
}

pub(super) fn select_word_at(model: &mut TextDocumentModel, words: Words, char_index: usize) {
    let word = word_range(model, words, char_index);
    model.set_selections(vec![TextSelection {
        anchor: word.start,
        cursor: word.end,
    }]);
}

/// The word at `char_index`, or the single character there when it is not
/// part of a word. A line break is never in it.
pub(super) fn word_range(
    model: &TextDocumentModel,
    words: Words,
    char_index: usize,
) -> Range<usize> {
    if words == Words::Deck
        && let Some(word) = deck_word(model, char_index)
    {
        return word.range;
    }
    let is_word = |index: usize| model.char_at(index).is_some_and(is_word_character);
    if is_word(char_index) || (char_index > 0 && is_word(char_index - 1)) {
        let mut start = char_index;
        while start > 0 && is_word(start - 1) {
            start -= 1;
        }
        start..end_of(model, char_index, is_word_character)
    } else if model
        .char_at(char_index)
        .is_some_and(|character| !matches!(character, '\r' | '\n'))
    {
        char_index..char_index + 1
    } else {
        char_index..char_index
    }
}

/// Where a move forward by word from `cursor` ends: past the blanks there
/// and the word or the punctuation after them.
pub(super) fn next_boundary(model: &TextDocumentModel, words: Words, cursor: usize) -> usize {
    let mut crossed = None;
    let mut at = cursor;
    while let Some(character) = model.char_at(at) {
        if words == Words::Deck {
            if crossed.is_none()
                && !character.is_whitespace()
                && let Some(word) = deck_word(model, at)
                && word.number
                && word.range.end > at
            {
                return word.range.end;
            }
            // A sign or a leading dot is its number's, not of the
            // punctuation before it.
            if crossed == Some(false) && number_starts(model, at) {
                break;
            }
        }
        if !crosses(&mut crossed, character) {
            break;
        }
        at = model.next_character(at);
    }
    at
}

/// [`next_boundary`] for a move backward.
pub(super) fn previous_boundary(model: &TextDocumentModel, words: Words, cursor: usize) -> usize {
    let mut crossed = None;
    let mut at = cursor;
    while at > 0 {
        let before = model.previous_character(at);
        let Some(character) = model.char_at(before) else {
            break;
        };
        if words == Words::Deck
            && crossed.is_none()
            && !character.is_whitespace()
            && let Some(word) = deck_word(model, before)
            && word.number
            && word.range.end > before
        {
            return word.range.start;
        }
        if !crosses(&mut crossed, character) {
            break;
        }
        at = before;
    }
    at
}

/// Whether a move by word goes on over `character`: over blanks until it
/// meets something else, and then over what is of that kind, a word or a run
/// of punctuation. `crossed` is whether that is a word, once it is met.
fn crosses(crossed: &mut Option<bool>, character: char) -> bool {
    if character.is_whitespace() {
        return crossed.is_none();
    }
    let word = is_word_character(character);
    *crossed.get_or_insert(word) == word
}

pub(super) fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$')
}

/// The first place from `from` on whose character is not one that `is`.
fn end_of(model: &TextDocumentModel, from: usize, is: impl Fn(char) -> bool) -> usize {
    let mut at = from;
    while model.char_at(at).is_some_and(&is) {
        at += 1;
    }
    at
}

/// A number or a name of a deck.
struct DeckWord {
    range: Range<usize>,
    number: bool,
}

/// The number or the name at `index`, or the one that ends there.
fn deck_word(model: &TextDocumentModel, index: usize) -> Option<DeckWord> {
    // Whatever a number or a dotted name can be written with, around `index`.
    let is_part =
        |character: char| is_word_character(character) || matches!(character, '.' | '+' | '-');
    let mut at = index;
    while at > 0 && model.char_at(at - 1).is_some_and(is_part) {
        at -= 1;
    }
    let mut ending = None;
    while at <= index && model.char_at(at).is_some_and(is_part) {
        let number = number_starts(model, at);
        let end = if number {
            number_end(model, at)
        } else if model.char_at(at).is_some_and(is_word_character) {
            name_end(model, at)
        } else {
            at += 1;
            continue;
        };
        let word = DeckWord {
            range: at..end,
            number,
        };
        if index < end {
            return Some(word);
        }
        ending = (index == end).then_some(word);
        at = end;
    }
    ending
}

fn is_digit(model: &TextDocumentModel, at: usize) -> bool {
    model
        .char_at(at)
        .is_some_and(|character| character.is_ascii_digit())
}

/// Whether a number starts at `at`: at a digit, at a dot before one, or at a
/// minus sign before either that takes nothing from what stands before it.
fn number_starts(model: &TextDocumentModel, at: usize) -> bool {
    let before = at.checked_sub(1).and_then(|before| model.char_at(before));
    let unsigned =
        |at| is_digit(model, at) || model.char_at(at) == Some('.') && is_digit(model, at + 1);
    let follows = |ends: &[char]| {
        before.is_some_and(|before| is_word_character(before) || ends.contains(&before))
    };
    if model.char_at(at) == Some('-') {
        unsigned(at + 1) && !follows(&['.', ')', ']', '}'])
    } else {
        unsigned(at) && !follows(&['.'])
    }
}

/// The end of the number that starts at `at`: its digits, with a dot and an
/// exponent among them, and the unit letters after them.
fn number_end(model: &TextDocumentModel, at: usize) -> usize {
    let digits = |from| end_of(model, from, |character| character.is_ascii_digit());
    let sign = usize::from(model.char_at(at) == Some('-'));
    let mut end = digits(at + sign);
    if model.char_at(end) == Some('.') && model.char_at(end + 1).is_some_and(is_word_character) {
        end = digits(end + 1);
    }
    if matches!(model.char_at(end), Some('e' | 'E'))
        && matches!(model.char_at(end + 1), Some('+' | '-'))
        && is_digit(model, end + 2)
    {
        end = digits(end + 2);
    }
    end_of(model, end, is_word_character)
}

/// The end of the name that starts at `at`, with its dots.
fn name_end(model: &TextDocumentModel, at: usize) -> usize {
    let mut end = end_of(model, at, is_word_character);
    while model.char_at(end) == Some('.') && model.char_at(end + 1).is_some_and(is_word_character) {
        end = end_of(model, end + 1, is_word_character);
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The word a double click at each `|` of `text` selects.
    fn double_clicked(words: Words, text: &str) -> String {
        let at = text.chars().position(|character| character == '|');
        let model = TextDocumentModel::from_source(&text.replace('|', ""));
        let word = word_range(&model, words, at.expect("the place clicked"));
        model.to_source()[word].to_owned()
    }

    #[test]
    fn a_double_click_in_a_deck_takes_a_number_or_a_dotted_name_whole() {
        let deck = Words::of(EditorSyntax::Spice);
        for (text, word) in [
            ("R1 in out 4.|7k", "4.7k"),
            ("R1 in out |4.7k", "4.7k"),
            ("R1 in out 4.7k|", "4.7k"),
            ("C1 out 0 1e|-9", "1e-9"),
            ("C1 out 0 1.5E-9|F", "1.5E-9F"),
            ("R1 a b 10M|eg", "10Meg"),
            ("V1 a 0 |-3.3", "-3.3"),
            ("V1 a 0 -3|.3", "-3.3"),
            (".param x={-|.5u*2}", "-.5u"),
            (".print v(X1.R|2)", "X1.R2"),
            (".print v(X|1.R2)", "X1.R2"),
            (".include models|.inc", "models.inc"),
            // A minus that takes one from the other is no sign.
            (".param y={a-|3.3}", "3.3"),
            (".param y={V(a)-|3.3}", "3.3"),
            (".param y={R1e-|9}", "9"),
            (".t|ran 1u 5m", "tran"),
            ("Q1 c b e 2N|3904", "2N3904"),
        ] {
            assert_eq!(double_clicked(deck, text), word, "{text:?}");
        }
        let veriloga = Words::of(EditorSyntax::VerilogA);
        assert_eq!(double_clicked(veriloga, "x = 4.|7k;"), "7k");
        assert_eq!(double_clicked(veriloga, "y = top.|u1;"), "u1");
    }

    /// Going back word by word over a deck's line stops before each number
    /// and at a name's dots, and going forward after them.
    #[test]
    fn moving_by_word_in_a_deck_crosses_a_number_whole() {
        let line = ".param x=-3.3 y=1e-9 R=X1.R2";
        let model = TextDocumentModel::from_source(line);
        let length = model.len_chars();
        let deck = Words::of(EditorSyntax::Spice);
        let mut at = length;
        let mut back = Vec::new();
        while at > 0 {
            at = previous_boundary(&model, deck, at);
            back.push(&line[at..]);
        }
        assert_eq!(
            back,
            [
                "R2",
                ".R2",
                "X1.R2",
                "=X1.R2",
                "R=X1.R2",
                "1e-9 R=X1.R2",
                "=1e-9 R=X1.R2",
                "y=1e-9 R=X1.R2",
                "-3.3 y=1e-9 R=X1.R2",
                "=-3.3 y=1e-9 R=X1.R2",
                "x=-3.3 y=1e-9 R=X1.R2",
                "param x=-3.3 y=1e-9 R=X1.R2",
                line,
            ]
        );
        let mut ahead = Vec::new();
        while at < length {
            at = next_boundary(&model, deck, at);
            ahead.push(&line[..at]);
        }
        assert_eq!(
            ahead,
            [
                ".",
                ".param",
                ".param x",
                ".param x=",
                ".param x=-3.3",
                ".param x=-3.3 y",
                ".param x=-3.3 y=",
                ".param x=-3.3 y=1e-9",
                ".param x=-3.3 y=1e-9 R",
                ".param x=-3.3 y=1e-9 R=",
                ".param x=-3.3 y=1e-9 R=X1",
                ".param x=-3.3 y=1e-9 R=X1.",
                line,
            ]
        );
    }
}
