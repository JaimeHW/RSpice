//! A task's deck as the snapshot composes it: the text it shares with the
//! run's other decks, and the cards spliced into it for this task alone.

use std::collections::BTreeSet;
use std::ops::{Deref, Range};
use std::sync::{Arc, OnceLock};

use rspice_results::deck_text::DeckText;
use rspice_vocabulary::product::ContentDigest;

/// A deck one or more tasks run. Its shared text is scanned once for every
/// task that shares it.
#[derive(Debug, Clone)]
pub(crate) struct TaskDeck {
    deck: DeckText,
    places: Arc<CardPlaces>,
    /// The digest of the deck written out, once it is asked for.
    text_digest: OnceLock<ContentDigest>,
}

/// Where a shared text takes the cards of a task, and what it names.
#[derive(Debug)]
struct CardPlaces {
    /// Behind the title line.
    title_end: usize,
    /// Before the terminal `.end`, or at the end of a text without one.
    end: usize,
    /// The line ending of the text's first line.
    newline: &'static str,
    veriloga: OnceLock<BTreeSet<String>>,
    model_sources: OnceLock<Arc<[String]>>,
}

impl TaskDeck {
    /// The deck that is `text` as it stands.
    pub(crate) fn whole(text: impl Into<Arc<str>>) -> Self {
        let deck = DeckText::whole(text);
        let text = deck.shared();
        let title = text.find('\n');
        let places = CardPlaces {
            title_end: title.map_or(text.len(), |at| at + 1),
            end: crate::netlist_preparation::terminal_end_card_offset(text).unwrap_or(text.len()),
            newline: match title {
                Some(at) if text[..at].ends_with('\r') => "\r\n",
                _ => "\n",
            },
            veriloga: OnceLock::new(),
            model_sources: OnceLock::new(),
        };
        Self {
            deck,
            places: Arc::new(places),
            text_digest: OnceLock::new(),
        }
    }

    /// Put `text` in place of `at` of the shared text.
    fn change(&mut self, at: Range<usize>, text: String) {
        self.text_digest = OnceLock::new();
        self.deck.replace(at, text);
    }

    /// The content digest of the deck written out, read once.
    pub(super) fn text_digest(&self) -> ContentDigest {
        *self.text_digest.get_or_init(|| self.deck.text_digest())
    }

    /// Whether this is `run`, the run's own deck, with nothing changed.
    pub(super) fn is(&self, run: &Self) -> bool {
        self.changes().is_empty() && self.shares_text_with(run)
    }

    /// Add the lines of `block` before the deck's `.end`, behind those added
    /// there already.
    pub(super) fn before_end(&mut self, block: &str) {
        if block.is_empty() {
            return;
        }
        let CardPlaces { end, newline, .. } = *self.places;
        let at = end..end;
        let added = self.deck.at(&at);
        let before = if added.is_empty() {
            &self.deck.shared()[..end]
        } else {
            added
        };
        // A deck that ends without a line ending still does afterwards.
        let open = !before.ends_with('\n');
        let mut lines = String::with_capacity(added.len() + block.len() + 2 * newline.len());
        lines.push_str(added);
        if open {
            lines.push_str(newline);
        }
        for line in block.lines() {
            lines.push_str(line);
            lines.push_str(newline);
        }
        if open && end == self.deck.shared().len() {
            lines.truncate(lines.len() - newline.len());
        }
        self.change(at, lines);
    }

    /// Put `block` behind the title line, ahead of every card of the deck.
    pub(super) fn after_title(&mut self, block: &str) {
        let CardPlaces {
            title_end, newline, ..
        } = *self.places;
        let at = title_end..title_end;
        let open = !self.deck.shared()[..title_end].ends_with('\n');
        let lines = format!(
            "{}{}{newline}{}",
            if open { newline } else { "" },
            block.trim(),
            self.deck.at(&at)
        );
        self.change(at, lines);
    }

    /// Put `card` in place of the line at `line` of the shared text.
    pub(super) fn set_line(&mut self, line: Range<usize>, card: String) {
        self.change(line, card);
    }

    /// Whether the deck holds `cards` as they are written.
    pub(super) fn holds(&self, cards: &str) -> bool {
        self.deck.parts().any(|part| part.contains(cards))
    }

    /// The `.veriloga` lines of the deck, which only its shared text has.
    pub(super) fn veriloga(&self) -> &BTreeSet<String> {
        self.places
            .veriloga
            .get_or_init(|| super::corner_veriloga::directive_lines(self.deck.shared()))
    }

    /// The model sources the deck's sealed-source comments name, which only
    /// its shared text has.
    pub(super) fn model_sources(&self) -> &Arc<[String]> {
        self.places
            .model_sources
            .get_or_init(|| rspice_model_library::sealed_model_sources(self.deck.shared()).into())
    }
}

/// Task decks are equal where the decks are.
impl PartialEq for TaskDeck {
    fn eq(&self, other: &Self) -> bool {
        self.deck == other.deck
    }
}

impl Eq for TaskDeck {}

impl Deref for TaskDeck {
    type Target = DeckText;

    fn deref(&self) -> &DeckText {
        &self.deck
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cards land where they do in a deck written out: before the `.end` in
    /// the order they are added, or at the end of a deck without one, in the
    /// deck's own line endings; and a card behind the title stands first.
    #[test]
    fn cards_land_where_a_written_deck_takes_them() {
        for (text, expected) in [
            (
                "title\nR1 a 0 1\n.end\nrest\n",
                "title\n.tran 1 2\nR1 a 0 1\n.op\n.temp 5\n.end\nrest\n",
            ),
            (
                "title\r\nR1 a 0 1\r\n.end\r\n",
                "title\r\n.tran 1 2\r\nR1 a 0 1\r\n.op\r\n.temp 5\r\n.end\r\n",
            ),
            (
                "title\nR1 a 0 1\n",
                "title\n.tran 1 2\nR1 a 0 1\n.op\n.temp 5\n",
            ),
            (
                "title\nR1 a 0 1",
                "title\n.tran 1 2\nR1 a 0 1\n.op\n.temp 5",
            ),
            ("title\n.end", "title\n.tran 1 2\n.op\n.temp 5\n.end"),
        ] {
            let mut deck = TaskDeck::whole(text);
            deck.before_end(".op");
            deck.before_end(".temp 5\n");
            deck.before_end("");
            let spliced = [".op", ".temp 5\n"]
                .iter()
                .fold(text.to_owned(), |deck, block| {
                    crate::netlist_preparation::splice_before_terminal_end_card(&deck, block)
                });
            assert_eq!(deck.text(), spliced);
            deck.after_title(".tran 1 2\n");
            assert_eq!(deck.text(), expected);
            assert!(deck.holds(".temp 5") && !deck.holds(".ac"));
        }
    }
}
