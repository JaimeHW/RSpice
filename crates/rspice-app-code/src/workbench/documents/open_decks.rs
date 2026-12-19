//! The decks open on the Netlist page: each deck with a tab, in the order
//! the tabs show them.

use super::deck_files::OpenDeck;
use crate::state::DeckId;

/// The decks open on the Netlist page, in the order their tabs show them.
#[derive(Debug, Clone, Default)]
pub struct OpenDecks {
    decks: Vec<OpenDeck>,
}

impl OpenDecks {
    /// Whether no deck is open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.decks.is_empty()
    }

    /// How many decks are open.
    #[must_use]
    pub fn len(&self) -> usize {
        self.decks.len()
    }

    /// The open decks, in the order their tabs show them.
    pub fn iter(&self) -> std::slice::Iter<'_, OpenDeck> {
        self.decks.iter()
    }

    /// The open decks, to change, in the order their tabs show them.
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, OpenDeck> {
        self.decks.iter_mut()
    }

    /// The deck whose tab shows first.
    #[must_use]
    pub fn first(&self) -> Option<&OpenDeck> {
        self.decks.first()
    }

    /// The deck whose tab shows first, to change.
    pub fn first_mut(&mut self) -> Option<&mut OpenDeck> {
        self.decks.first_mut()
    }

    /// The open deck `id`.
    #[must_use]
    pub fn get(&self, id: DeckId) -> Option<&OpenDeck> {
        self.decks.iter().find(|deck| deck.id == id)
    }

    /// The open deck `id`, to change.
    pub fn get_mut(&mut self, id: DeckId) -> Option<&mut OpenDeck> {
        self.decks.iter_mut().find(|deck| deck.id == id)
    }

    /// Whether the deck `id` is open.
    #[must_use]
    pub fn contains(&self, id: DeckId) -> bool {
        self.get(id).is_some()
    }

    /// Hold `deck` open: in the place of the deck of its id when that one
    /// is open, else after the others.
    pub fn put(&mut self, deck: OpenDeck) {
        match self.decks.iter_mut().find(|open| open.id == deck.id) {
            Some(open) => *open = deck,
            None => self.decks.push(deck),
        }
    }

    /// Let go of the deck `id`, which is returned when it was open.
    pub fn remove(&mut self, id: DeckId) -> Option<OpenDeck> {
        let at = self.decks.iter().position(|deck| deck.id == id)?;
        Some(self.decks.remove(at))
    }

    /// Let go of every open deck, which are returned.
    pub fn take_all(&mut self) -> Vec<OpenDeck> {
        std::mem::take(&mut self.decks)
    }
}

impl<'a> IntoIterator for &'a OpenDecks {
    type Item = &'a OpenDeck;
    type IntoIter = std::slice::Iter<'a, OpenDeck>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
