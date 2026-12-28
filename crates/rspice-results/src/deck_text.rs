//! Decks held as what they change of a text they share.
//!
//! The decks of one run differ in a few lines: the draws of a trial, the
//! voltage of a supply, the card of an analysis. Each is held as those lines
//! beside the one text they all share, so a run of thousands of trials of a
//! process kit holds little more than one deck. [`DeckText::text`] writes a
//! deck out in full, and is how anything reads what an engine was given.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

/// What stands in a deck in place of the bytes `from..to` of the text it
/// shares: lines added where `from` is `to`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DeckChange {
    pub from: usize,
    pub to: usize,
    pub text: String,
}

/// One deck: a text it may share with others, and what it changes of it.
#[derive(Debug, Clone)]
pub struct DeckText {
    shared: Arc<str>,
    /// In the order of the text, none over another.
    changes: Vec<DeckChange>,
}

impl DeckText {
    /// The deck that is `text` as it stands.
    pub fn whole(text: impl Into<Arc<str>>) -> Self {
        Self {
            shared: text.into(),
            changes: Vec::new(),
        }
    }

    /// The text the deck shares.
    #[must_use]
    pub fn shared(&self) -> &Arc<str> {
        &self.shared
    }

    /// What the deck changes of [`Self::shared`], in the order of the text.
    #[must_use]
    pub fn changes(&self) -> &[DeckChange] {
        &self.changes
    }

    /// What tells this deck from the others of its run.
    #[must_use]
    pub fn key(&self) -> DeckKey<'_> {
        (Arc::as_ptr(&self.shared).cast::<u8>().addr(), &self.changes)
    }

    /// Whether `self` and `other` hold one copy of the text they share.
    #[must_use]
    pub fn shares_text_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// What stands at `at` of the shared text: the text itself, or what the
    /// deck put in its place.
    #[must_use]
    pub fn at(&self, at: &Range<usize>) -> &str {
        self.changes
            .iter()
            .find(|change| (change.from..change.to) == *at)
            .map_or_else(|| &self.shared[at.clone()], |change| &change.text)
    }

    /// Put `text` in place of `at` of the shared text, and of what the deck
    /// had put there.
    ///
    /// # Panics
    ///
    /// Where `at` lies over part of another change: a deck replaces whole
    /// lines.
    pub fn replace(&mut self, at: Range<usize>, text: String) {
        let place = self.place(&at);
        match self.changes.get_mut(place) {
            Some(change) if (change.from..change.to) == at => change.text = text,
            _ => self.changes.insert(
                place,
                DeckChange {
                    from: at.start,
                    to: at.end,
                    text,
                },
            ),
        }
    }

    /// Where the change at `at` stands among the deck's changes, or would.
    fn place(&self, at: &Range<usize>) -> usize {
        let place = self
            .changes
            .partition_point(|change| (change.from, change.to) < (at.start, at.end));
        let clear = place
            .checked_sub(1)
            .is_none_or(|before| self.changes[before].to <= at.start)
            && self
                .changes
                .get(place)
                .is_none_or(|after| after.from >= at.end || (after.from..after.to) == *at);
        assert!(clear, "a deck's change lies over another");
        place
    }

    /// The deck's text in its parts, in order.
    pub fn parts(&self) -> impl Iterator<Item = &str> {
        let mut from = 0;
        self.changes
            .iter()
            .flat_map(move |change| {
                let before = &self.shared[from..change.from];
                from = change.to;
                [before, change.text.as_str()]
            })
            .chain(std::iter::once(
                &self.shared[self.changes.last().map_or(0, |change| change.to)..],
            ))
    }

    /// How many bytes the deck is, written out.
    #[must_use]
    pub fn len(&self) -> usize {
        self.parts().map(str::len).sum()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.parts().all(str::is_empty)
    }

    /// The deck in full, as its engine reads it.
    #[must_use]
    pub fn text(&self) -> Cow<'_, str> {
        if self.changes.is_empty() {
            return Cow::Borrowed(&self.shared);
        }
        let mut text = String::with_capacity(self.len());
        text.extend(self.parts());
        Cow::Owned(text)
    }

    /// [`Self::text`], shared rather than copied where the deck changes
    /// nothing of its text.
    #[must_use]
    pub fn written(&self) -> Arc<str> {
        match self.text() {
            Cow::Borrowed(_) => Arc::clone(&self.shared),
            Cow::Owned(text) => text.into(),
        }
    }
}

/// Where the text a deck shares is held, and what the deck changes of it.
pub type DeckKey<'a> = (usize, &'a [DeckChange]);

/// Decks are equal where their text is, however each is held.
impl PartialEq for DeckText {
    fn eq(&self, other: &Self) -> bool {
        (self.shares_text_with(other) && self.changes == other.changes)
            || (self.len() == other.len() && self.text() == other.text())
    }
}

impl Eq for DeckText {}

impl<T: Into<Arc<str>>> From<T> for DeckText {
    fn from(text: T) -> Self {
        Self::whole(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deck reads as its text with every change made, whatever the order
    /// they were made in, and holds only the changes.
    #[test]
    fn a_deck_reads_as_its_text_with_its_changes_made() {
        let text = "title\nV1 a 0 1\nR1 a 0 1k\n.end\n";
        let shared = DeckText::whole(text);
        let mut deck = shared.clone();
        let source = 6..14;
        let end = 25..25;
        assert_eq!(deck.at(&source), "V1 a 0 1");
        deck.replace(end.clone(), ".options temp=27\n".to_owned());
        deck.replace(source.clone(), "V1 a 0 2".to_owned());
        deck.replace(source.clone(), format!("{} AC 1", deck.at(&source)));
        deck.replace(end.clone(), format!("{}.op\n", deck.at(&end)));
        let written = "title\nV1 a 0 2 AC 1\nR1 a 0 1k\n.options temp=27\n.op\n.end\n";
        assert_eq!(deck.text(), written);
        assert_eq!(deck.len(), written.len());
        assert!(deck.shares_text_with(&shared));
        assert_eq!(deck, DeckText::whole(written));
        assert_ne!(deck, shared);
    }
}
