//! The decks a project's retained runs executed, as the file keeps them.
//!
//! A dataset explains what a run produced; its deck explains what the engine
//! was given to produce it, and until this was written the second half lived
//! only in the session that ran it. Reopening a project therefore reopened
//! every retained result with nothing to say about the source behind it.
//!
//! # One text, however many points solved it
//!
//! The points of a run solve one text with a few lines changed, and the
//! session archive holds it so. The file keeps the same shape: each text once
//! in [`ProjectExecutedDecks::texts`], and for each point which text its deck
//! is made of and what it changes there. Writing every deck out would multiply
//! the largest text this application holds by the point count, and would hand
//! the archive back more than its own ceiling lets it hold.
//!
//! The two halves are one field because they are one fact with a
//! cross-reference invariant — a point naming a text the file does not
//! carry, and a text no point names, are both refusals — and a shape whose
//! halves can be written apart is a shape they can disagree in.
//!
//! # What is not written
//!
//! The sealed model sources each point carries in memory are absent, and are
//! re-read from the deck's own comments on load. The comment is what the
//! engine was given; a label persisted beside it could name a source the deck
//! does not actually contain.

use super::*;
use rspice_results::deck_text::{DeckChange, DeckText};
use std::collections::HashMap;

/// The decks every retained run executed, their texts deduplicated across the
/// project.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectExecutedDecks {
    /// The distinct texts the decks are made of, each written once, as a deck
    /// that changes nothing of it, and referenced by index.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<DeckText>,
    /// The exact deck each retained run's engine read, per point.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decks: Vec<ProjectExecutedDeck>,
}

/// One retained run's executed decks, as the project file writes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectExecutedDeck {
    /// The run sequence the session archive keys on, which is also the
    /// `runs[].id` this file persists.
    pub run_id: u64,
    pub points: Vec<ProjectExecutedDeckPoint>,
}

/// One dispatched task, and the deck its engine read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectExecutedDeckPoint {
    pub label: String,
    /// The text the deck is made of, by its index in
    /// [`ProjectExecutedDecks::texts`].
    pub text: usize,
    /// What the deck changes of that text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<DeckChange>,
}

impl ProjectExecutedDeckPoint {
    /// The deck of this point of run `run_id`, made of one of `texts`.
    /// Refused where the file is damaged: it carries no such text, or the
    /// changes are none that text can take.
    fn deck(&self, run_id: u64, texts: &[DeckText]) -> Result<DeckText, String> {
        let text = texts.get(self.text).ok_or_else(|| {
            format!(
                "executed deck for simulation run {run_id} references text {} of {}",
                self.text,
                texts.len()
            )
        })?;
        text.changed(self.changes.clone()).ok_or_else(|| {
            format!(
                "executed deck for simulation run {run_id} makes changes that do not fit its \
                 text, at {}",
                self.label
            )
        })
    }
}

impl ProjectExecutedDecks {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.texts.is_empty() && self.decks.is_empty()
    }

    /// Project the session archive into the file's deduplicated shape.
    ///
    /// Only runs still in the history contribute: retention discards a dataset
    /// and its deck together, and a deck written for a run the file does not
    /// contain would reload as an artifact nothing can open.
    pub fn from_archive(
        archive: &rspice_results::executed_deck::ExecutedDeckArchive,
        retained_runs: impl Iterator<Item = u64> + Clone,
    ) -> Self {
        let mut texts: Vec<DeckText> = Vec::new();
        let mut places: HashMap<ContentDigest, usize> = HashMap::new();
        let mut decks: Vec<ProjectExecutedDeck> = Vec::new();
        for record in archive.iter() {
            if !retained_runs.clone().any(|id| id == record.run_id) {
                continue;
            }
            let points = record
                .points
                .iter()
                .map(|point| {
                    // Content rather than allocation identity, read by digest:
                    // the archive shares one allocation between the points of
                    // a run, and two runs' identical texts are separate
                    // allocations that would otherwise both be written. The
                    // text is shared, never copied.
                    let shared = point.deck.unchanged();
                    let text = *places.entry(shared.digest()).or_insert_with(|| {
                        texts.push(shared);
                        texts.len() - 1
                    });
                    ProjectExecutedDeckPoint {
                        label: point.label.clone(),
                        text,
                        changes: point.deck.changes().to_vec(),
                    }
                })
                .collect();
            decks.push(ProjectExecutedDeck {
                run_id: record.run_id,
                points,
            });
        }
        Self { texts, decks }
    }

    /// Rebuild the session archive, sharing one allocation per distinct text
    /// exactly as the archive that wrote it did, and its digest.
    ///
    /// The caps are re-applied by [`ExecutedDeckArchive::restore`]: a file
    /// carrying more than a session could have held is refused, not trimmed.
    pub fn into_archive(
        self,
    ) -> Result<rspice_results::executed_deck::ExecutedDeckArchive, String> {
        // A deck's changes are the cards a run set and an analysis write;
        // the comments that name its model sources stand in the text.
        let model_sources: Vec<Vec<String>> = self
            .texts
            .iter()
            .map(|text| rspice_model_library::sealed_model_sources(text.shared()))
            .collect();
        let records = self
            .decks
            .iter()
            .map(|deck| {
                let points = deck
                    .points
                    .iter()
                    .map(|point| {
                        Ok(rspice_results::executed_deck::ExecutedDeckPoint::new(
                            point.label.clone(),
                            point.deck(deck.run_id, &self.texts)?,
                            model_sources[point.text].clone(),
                        ))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(rspice_results::executed_deck::ExecutedDeck {
                    run_id: deck.run_id,
                    points,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        rspice_results::executed_deck::ExecutedDeckArchive::restore(records)
    }

    /// Keep the decks of the runs in `run_sequences` that read, one a run, with the texts
    /// they name and no other.
    pub(super) fn retain_readable(&mut self, run_sequences: &HashSet<u64>) {
        let mut owners = HashSet::new();
        let held = &self.texts;
        self.decks.retain(|deck| {
            run_sequences.contains(&deck.run_id)
                && !deck.points.is_empty()
                && deck
                    .points
                    .iter()
                    .all(|point| point.deck(deck.run_id, held).is_ok())
                && owners.insert(deck.run_id)
        });
        let mut kept = vec![None; held.len()];
        let mut texts = Vec::new();
        for point in self.decks.iter_mut().flat_map(|deck| &mut deck.points) {
            let at = *kept[point.text].get_or_insert_with(|| {
                texts.push(held[point.text].clone());
                texts.len() - 1
            });
            point.text = at;
        }
        self.texts = texts;
    }

    /// What a persisted executed-deck set has to be before it is installed.
    ///
    /// The size and count ceilings are re-applied by
    /// [`ExecutedDeckArchive::restore`] when the archive is actually built.
    /// What is checked here is the shape the file claims: that every deck
    /// belongs to a run this file also contains, that no run has two, that
    /// each point's changes fit its text, and that the text table is exactly
    /// the set the points reference. An unreferenced text is not a harmless
    /// leftover — it is deck text riding along in a project that nothing
    /// accounts for and nothing shows.
    pub(super) fn validate(&self, run_sequences: &HashSet<u64>) -> Result<(), String> {
        let mut owners = HashSet::new();
        let mut referenced = HashSet::new();
        for deck in &self.decks {
            if !run_sequences.contains(&deck.run_id) {
                return Err(format!(
                    "executed deck names simulation run {} which is not in persisted history",
                    deck.run_id
                ));
            }
            if !owners.insert(deck.run_id) {
                return Err(format!(
                    "duplicate executed deck for simulation run {}",
                    deck.run_id
                ));
            }
            if deck.points.is_empty() {
                return Err(format!(
                    "executed deck for simulation run {} holds no point",
                    deck.run_id
                ));
            }
            for point in &deck.points {
                point.deck(deck.run_id, &self.texts)?;
                referenced.insert(point.text);
            }
        }
        if referenced.len() != self.texts.len() {
            return Err(format!(
                "{} of {} executed-deck texts are referenced by no retained point",
                self.texts.len() - referenced.len(),
                self.texts.len()
            ));
        }
        Ok(())
    }
}
