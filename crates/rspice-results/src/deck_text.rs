//! Decks held as what they change of a text they share.
//!
//! The decks of one run differ in a few lines: the draws of a trial, the
//! voltage of a supply, the card of an analysis. Each is held as those lines
//! beside the one text they all share, so a run of thousands of trials of a
//! process kit holds little more than one deck. [`DeckText::text`] writes a
//! deck out in full, and is how anything reads what an engine was given.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use rspice_vocabulary::canonical::CanonicalWriter;
use rspice_vocabulary::product::ContentDigest;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest as _, Sha256};

use crate::executed_deck::deck_digest;

/// A text decks share, and its content digest, taken once for them all.
#[derive(Debug)]
struct SharedText {
    text: Arc<str>,
    digest: OnceLock<ContentDigest>,
}

/// What stands in a deck in place of the bytes `from..to` of the text it
/// shares: lines added where `from` is `to`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeckChange {
    pub from: usize,
    pub to: usize,
    pub text: String,
}

/// One deck: a text it may share with others, and what it changes of it.
#[derive(Debug, Clone)]
pub struct DeckText {
    shared: Arc<SharedText>,
    /// In the order of the text, none over another.
    changes: Vec<DeckChange>,
}

impl DeckText {
    /// The deck that is `text` as it stands.
    pub fn whole(text: impl Into<Arc<str>>) -> Self {
        Self {
            shared: Arc::new(SharedText {
                text: text.into(),
                digest: OnceLock::new(),
            }),
            changes: Vec::new(),
        }
    }

    /// The text the deck shares.
    #[must_use]
    pub fn shared(&self) -> &Arc<str> {
        &self.shared.text
    }

    /// What the deck changes of [`Self::shared`], in the order of the text.
    #[must_use]
    pub fn changes(&self) -> &[DeckChange] {
        &self.changes
    }

    /// The text the deck shares, as a deck that changes nothing of it.
    #[must_use]
    pub fn unchanged(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            changes: Vec::new(),
        }
    }

    /// The deck that makes `changes` of the text this one shares. `None`
    /// where no deck makes them: one lies outside the text or cuts a
    /// character, or they are out of order or lie over one another.
    #[must_use]
    pub fn changed(&self, changes: Vec<DeckChange>) -> Option<Self> {
        let in_text = |change: &DeckChange| self.shared.text.get(change.from..change.to).is_some();
        let apart = |pair: &[DeckChange]| {
            pair[0].to <= pair[1].from && (pair[0].from, pair[0].to) != (pair[1].from, pair[1].to)
        };
        (changes.iter().all(in_text) && changes.windows(2).all(apart)).then(|| Self {
            shared: Arc::clone(&self.shared),
            changes,
        })
    }

    /// What tells this deck from the others of its run.
    #[must_use]
    pub fn key(&self) -> DeckKey<'_> {
        let shared = Arc::as_ptr(&self.shared.text).cast::<u8>().addr();
        (shared, &self.changes)
    }

    /// Whether `self` and `other` hold one copy of the text they share.
    #[must_use]
    pub fn shares_text_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared.text, &other.shared.text)
    }

    /// What stands at `at` of the shared text: the text itself, or what the
    /// deck put in its place.
    #[must_use]
    pub fn at(&self, at: &Range<usize>) -> &str {
        self.changes
            .iter()
            .find(|change| (change.from..change.to) == *at)
            .map_or_else(|| &self.shared.text[at.clone()], |change| &change.text)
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
                let before = &self.shared.text[from..change.from];
                from = change.to;
                [before, change.text.as_str()]
            })
            .chain(std::iter::once(
                &self.shared.text[self.changes.last().map_or(0, |change| change.to)..],
            ))
    }

    /// The lines of the deck, as [`str::lines`] gives those of its text,
    /// without writing it out.
    pub fn lines(&self) -> impl Iterator<Item = Cow<'_, str>> {
        let mut parts = self.parts();
        let mut rest = "";
        std::iter::from_fn(move || {
            let mut line: Option<Cow<'_, str>> = None;
            loop {
                if rest.is_empty() {
                    match parts.next() {
                        Some(part) => rest = part,
                        None => return line,
                    }
                    continue;
                }
                let (piece, behind) = rest
                    .split_once('\n')
                    .map_or((rest, None), |(piece, behind)| (piece, Some(behind)));
                rest = behind.unwrap_or_default();
                let read = match line.take() {
                    Some(begun) => begun + piece,
                    None => Cow::Borrowed(piece),
                };
                if behind.is_none() {
                    line = Some(read);
                    continue;
                }
                return Some(match read {
                    Cow::Borrowed(read) => Cow::Borrowed(read.strip_suffix('\r').unwrap_or(read)),
                    Cow::Owned(mut read) => {
                        if read.ends_with('\r') {
                            read.pop();
                        }
                        Cow::Owned(read)
                    }
                });
            }
        })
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
            return Cow::Borrowed(&self.shared.text);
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
            Cow::Borrowed(_) => Arc::clone(&self.shared.text),
            Cow::Owned(text) => text.into(),
        }
    }

    /// The bytes the deck holds of its own, beside the text it shares.
    #[must_use]
    pub fn own_bytes(&self) -> usize {
        self.changes
            .iter()
            .map(|change| size_of::<DeckChange>() + change.text.len())
            .sum()
    }

    /// What tells the deck from others by its content: the digest of its text
    /// for a deck that changes nothing, and otherwise one of the text it
    /// shares and its changes, so that a run's decks are not each read in full
    /// to tell them apart.
    #[must_use]
    pub fn digest(&self) -> ContentDigest {
        let shared = *self
            .shared
            .digest
            .get_or_init(|| deck_digest(&self.shared.text));
        if self.changes.is_empty() {
            return shared;
        }
        let mut writer = CanonicalWriter::new("rspice.changed-deck/v1");
        writer.digest(shared);
        writer.sequence(self.changes.len());
        for change in &self.changes {
            writer.usize(change.from);
            writer.usize(change.to);
            writer.string(&change.text);
        }
        writer.finish()
    }

    /// The content digest of the deck written out, which an engine takes of
    /// the text it is given. It reads the whole deck.
    #[must_use]
    pub fn text_digest(&self) -> ContentDigest {
        if self.changes.is_empty() {
            return self.digest();
        }
        let mut hash = Sha256::new();
        for part in self.parts() {
            hash.update(part.as_bytes());
        }
        ContentDigest::from_bytes(hash.finalize().into())
    }
}

/// Where the text a deck shares is held, and what the deck changes of it.
pub type DeckKey<'a> = (usize, &'a [DeckChange]);

/// A deck is stored as its text.
impl Serialize for DeckText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text())
    }
}

impl<'de> Deserialize<'de> for DeckText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::whole)
    }
}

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
        assert!(deck.lines().eq(written.lines()));
        assert!(deck.shares_text_with(&shared));
        assert_eq!(deck, DeckText::whole(written));
        assert_ne!(deck, shared);
        assert_eq!(shared.digest(), deck_digest(text));
        assert_ne!(deck.digest(), shared.digest());
        assert_eq!(deck.text_digest(), deck_digest(written));
    }
}
