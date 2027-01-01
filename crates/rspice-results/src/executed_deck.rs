//! Retained executed decks with bounded history and shared source text.
//!
//! Project persistence retains these records alongside run receipts. Readers
//! verify exact deck bytes against the prepared receipt's source-content digest.
//! Dataset pruning also removes its decks; a missing entry remains explicit.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use crate::deck_text::DeckText;
use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

/// How many runs' decks one session keeps.
///
/// Four, because the question this answers is nearly always about the run just
/// finished or the one before it, and a deck is the largest text this
/// application holds per point.
pub const MAX_RETAINED_RUNS: usize = 4;

/// Why a run's executed source cannot be opened.
///
/// One sentence, in one place, for every surface that reports the absence: the
/// Results manifest, the jobs manager, the inspector, the corner report, the
/// netlist run strip and the command palette. It lives beside the archive
/// because the archive is what decides the answer — decks are written to the
/// project file, so a reopened project reopens the decks its retained runs
/// executed, and an absent one is this module's retention policy rather than a
/// fact about which session ran the dataset. `7d1f952ae` retracted that claim
/// and corrected one of the surfaces making it; the rest went on saying it.
#[must_use]
pub fn absent_deck_reason() -> &'static str {
    static REASON: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!("only the last {MAX_RETAINED_RUNS} runs' inputs are kept, and this run is older")
    });
    &REASON
}

/// The total distinct deck text one session keeps, across every retained run.
pub const MAX_RETAINED_BYTES: usize = 8 * 1024 * 1024;

/// One point of a run, and the source its engine read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutedDeckPoint {
    /// The task label the run dispatched this point under.
    pub label: String,
    /// The task that solved this point, which its result names as its source.
    pub task: Option<AnalysisInstanceId>,
    /// The deck the engine was given: the text it shares with the run's other
    /// points, and what it changes of it. [`DeckText::text`] writes it out as
    /// the engine read it.
    pub deck: DeckText,
    /// What the deck's own sealed-source comments say the model blocks in it
    /// came from, in the order they appear.
    ///
    /// Read back out of the deck rather than carried beside it: the comment is
    /// what the engine was given, so a label here can never describe a source
    /// the deck does not actually contain.
    pub model_sources: Vec<String>,
}

impl ExecutedDeckPoint {
    pub fn new(
        label: impl Into<String>,
        deck: impl Into<DeckText>,
        model_sources: Vec<String>,
    ) -> Self {
        Self {
            label: label.into(),
            task: None,
            deck: deck.into(),
            model_sources,
        }
    }

    /// This point as `task` solved it.
    #[must_use]
    pub fn solved_by(self, task: Option<AnalysisInstanceId>) -> Self {
        Self { task, ..self }
    }
}

/// A deck's content digest: the SHA-256 of its exact UTF-8 text, as the
/// netlist document reads one.
#[must_use]
pub fn deck_digest(deck: &str) -> ContentDigest {
    ContentDigest::from_bytes(Sha256::digest(deck.as_bytes()).into())
}

/// Every deck one run executed, in the order its tasks were dispatched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutedDeck {
    pub run_id: u64,
    pub points: Vec<ExecutedDeckPoint>,
}

impl ExecutedDeck {
    /// The deck text this record holds: each text its points share once, and
    /// what each point changes of it.
    ///
    /// This is what a retained run's decks cost, and the only spelling of it:
    /// the archive's own size ceiling and the Save page's per-run accounting
    /// both read it, so neither can report a size the other does not enforce.
    #[must_use]
    pub fn bytes(&self) -> usize {
        let mut seen = HashSet::new();
        self.points
            .iter()
            .map(|point| {
                let shared = point.deck.shared();
                let first = seen.insert(Arc::as_ptr(shared).cast::<u8>());
                point.deck.own_bytes() + if first { shared.len() } else { 0 }
            })
            .sum()
    }

    /// The point at an index, or the first one when there is no choice to make.
    pub fn point(&self, index: usize) -> Option<&ExecutedDeckPoint> {
        self.points.get(index).or_else(|| self.points.first())
    }

    /// Where among the points the one `task` solved is. The one point of a
    /// run that has no other answers whatever task is asked for.
    #[must_use]
    pub fn point_solved_by(&self, task: Option<AnalysisInstanceId>) -> Option<usize> {
        task.and_then(|task| {
            self.points
                .iter()
                .position(|point| point.task == Some(task))
        })
        .or((self.points.len() == 1).then_some(0))
    }

    /// Every model source any point of this run was given, once each.
    ///
    /// Order is first appearance, so a reader sees the run's model sources in
    /// the order the run's own decks state them.
    pub fn model_sources(&self) -> Vec<String> {
        let mut sources: Vec<String> = Vec::new();
        for point in &self.points {
            for source in &point.model_sources {
                if !sources.iter().any(|held| held == source) {
                    sources.push(source.clone());
                }
            }
        }
        sources
    }
}

/// What the last completed run of a deck read: the deck as it was typed, and
/// each file it included. A run's executed decks hold the text the engine was
/// given, with the included files written into it; this holds the files, which
/// the deck and its includes are compared with as they are edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeckReading {
    /// The deck, by its identity in the project.
    pub deck: Uuid,
    /// The run's sequence.
    pub run_id: u64,
    /// The deck's text.
    pub text: Arc<str>,
    /// The path and the text of each file it included, in the order the run
    /// read them.
    pub includes: Vec<(String, Arc<str>)>,
}

/// The executed decks this session still holds, oldest first, and what the
/// last run of each deck read.
#[derive(Debug, Clone, Default)]
pub struct ExecutedDeckArchive {
    runs: Arc<VecDeque<ExecutedDeck>>,
    readings: Arc<Vec<DeckReading>>,
}

impl ExecutedDeckArchive {
    /// Seals one run's decks, evicting oldest-first to stay inside both caps.
    ///
    /// A record with no points is not retained: an empty archive entry would
    /// report a run whose deck is held and then show nothing, which is worse
    /// than reporting that nothing is held.
    pub fn retain(&mut self, deck: ExecutedDeck) {
        if deck.points.is_empty() {
            return;
        }
        let runs = Arc::make_mut(&mut self.runs);
        runs.retain(|held| held.run_id != deck.run_id);
        runs.push_back(deck);
        while runs.len() > MAX_RETAINED_RUNS {
            runs.pop_front();
        }
        // The newest run is never evicted for size: a single deck larger than
        // the whole budget is still the answer to the question being asked,
        // and dropping it would leave the archive empty at exactly the moment
        // a reader looked.
        while runs.len() > 1
            && runs.iter().map(ExecutedDeck::bytes).sum::<usize>() > MAX_RETAINED_BYTES
        {
            runs.pop_front();
        }
    }

    /// Keep `reading` as what the last run of its deck read, in place of the
    /// one before. There is one a deck, so the two ceilings, which bound a
    /// history of runs, leave them out.
    pub fn keep_reading(&mut self, reading: DeckReading) {
        let readings = Arc::make_mut(&mut self.readings);
        readings.retain(|held| held.deck != reading.deck);
        readings.push(reading);
    }

    /// What the last run of each deck read. One stays while its run is
    /// deleted, as the run can be put back; a project is saved without it
    /// then.
    #[must_use]
    pub fn readings(&self) -> &[DeckReading] {
        &self.readings
    }

    /// Take every run's decks out, oldest first.
    pub fn take_runs(&mut self) -> Vec<ExecutedDeck> {
        Arc::unwrap_or_clone(std::mem::take(&mut self.runs)).into()
    }

    /// The decks one run executed, if this session still holds them.
    pub fn get(&self, run_id: u64) -> Option<&ExecutedDeck> {
        self.runs.iter().find(|deck| deck.run_id == run_id)
    }

    /// Every retained run's decks, oldest first.
    ///
    /// Oldest first is the eviction order, so writing this out and reading it
    /// back reproduces the archive rather than a reordering of it.
    pub fn iter(&self) -> impl Iterator<Item = &ExecutedDeck> {
        self.runs.iter()
    }

    /// What one run's retained decks cost, or `None` when none are held.
    #[must_use]
    pub fn run_bytes(&self, run_id: u64) -> Option<usize> {
        self.get(run_id).map(ExecutedDeck::bytes)
    }

    /// Drop the decks of every run `keep` does not name.
    ///
    /// Called by dataset retention rather than by a timer: a deck outliving
    /// the dataset it explains is an artifact nothing can open, and it would
    /// still be counted against both this archive's ceiling and the project's
    /// storage.
    pub fn retain_runs(&mut self, keep: impl Fn(u64) -> bool) {
        Arc::make_mut(&mut self.runs).retain(|deck| keep(deck.run_id));
    }

    /// Snapshot identity stays valid because every archive mutation detaches
    /// storage shared with another archive or a retained cache key.
    pub fn shares_content_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.runs, &other.runs) && Arc::ptr_eq(&self.readings, &other.readings)
    }

    /// Install a project's retained decks, oldest first.
    ///
    /// Refuses any set [`Self::retain`] could not itself have produced. The
    /// caps are not advisory: they are the reason this archive is bounded at
    /// all, and a file that carries more than a session could hold was not
    /// written by one. It is rejected rather than trimmed, because trimming
    /// would silently accept the rewritten half of the file it kept.
    pub fn restore(records: Vec<ExecutedDeck>) -> Result<Self, String> {
        if records.len() > MAX_RETAINED_RUNS {
            return Err(format!(
                "executed decks for {} runs exceed the archive limit of \
                 {MAX_RETAINED_RUNS}",
                records.len()
            ));
        }
        let mut seen: Vec<u64> = Vec::with_capacity(records.len());
        for record in &records {
            if record.points.is_empty() {
                return Err(format!(
                    "executed deck for run {} holds no point",
                    record.run_id
                ));
            }
            if seen.contains(&record.run_id) {
                return Err(format!(
                    "run {} has more than one executed deck",
                    record.run_id
                ));
            }
            seen.push(record.run_id);
        }
        // One run is never evicted for size, so one oversized run is a state
        // the archive really does reach. Two are not.
        let total = records.iter().map(ExecutedDeck::bytes).sum::<usize>();
        if records.len() > 1 && total > MAX_RETAINED_BYTES {
            return Err(format!(
                "executed decks hold {total} bytes across {} runs, over the archive \
                 budget of {MAX_RETAINED_BYTES}",
                records.len()
            ));
        }
        Ok(Self {
            runs: Arc::new(records.into()),
            readings: Arc::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(label: &str, deck: &Arc<str>) -> ExecutedDeckPoint {
        ExecutedDeckPoint::new(label, DeckText::whole(Arc::clone(deck)), Vec::new())
    }

    fn deck_of(run_id: u64, text: &str, points: usize) -> ExecutedDeck {
        let deck: Arc<str> = Arc::from(text);
        ExecutedDeck {
            run_id,
            points: (0..points)
                .map(|index| point(&format!("point {index}"), &deck))
                .collect(),
        }
    }

    #[test]
    fn points_that_solved_one_source_are_counted_and_held_once() {
        let record = deck_of(1, &"x".repeat(1000), 40);
        assert_eq!(
            record.bytes(),
            1000,
            "forty points over one shared source is one source"
        );
    }

    #[test]
    fn the_archive_keeps_the_newest_runs_and_states_what_it_dropped_by_absence() {
        let mut archive = ExecutedDeckArchive::default();
        for run_id in 1..=6 {
            archive.retain(deck_of(run_id, &format!("run {run_id}\n.end\n"), 2));
        }
        assert!(archive.get(6).is_some());
        assert!(archive.get(3).is_some());
        assert!(
            archive.get(2).is_none() && archive.get(1).is_none(),
            "the oldest runs are dropped, and absence is how that is reported"
        );
    }

    #[test]
    fn one_run_larger_than_the_whole_budget_is_still_the_run_that_is_kept() {
        let mut archive = ExecutedDeckArchive::default();
        archive.retain(deck_of(1, &"x".repeat(1024), 1));
        archive.retain(deck_of(2, &"y".repeat(MAX_RETAINED_BYTES + 1), 1));
        assert!(
            archive.get(2).is_some(),
            "the newest run is never evicted for size"
        );
        assert!(
            archive.get(1).is_none(),
            "and the older one made room for it"
        );
    }

    #[test]
    fn a_restored_archive_is_held_to_the_ceilings_a_session_is_held_to() {
        let held = ExecutedDeckArchive::restore(
            (1..=MAX_RETAINED_RUNS as u64)
                .map(|run_id| deck_of(run_id, &format!("run {run_id}\n.end\n"), 2))
                .collect(),
        )
        .expect("a full archive is a shape a session reaches");
        assert!(held.get(1).is_some() && held.get(4).is_some());

        let error = ExecutedDeckArchive::restore(
            (1..=MAX_RETAINED_RUNS as u64 + 1)
                .map(|run_id| deck_of(run_id, &format!("run {run_id}\n.end\n"), 1))
                .collect(),
        )
        .expect_err("a session evicts before it holds a fifth run");
        assert!(error.contains("exceed the archive limit"), "{error}");

        let error = ExecutedDeckArchive::restore(vec![
            deck_of(1, &"x".repeat(MAX_RETAINED_BYTES), 1),
            deck_of(2, &"y".repeat(MAX_RETAINED_BYTES), 1),
        ])
        .expect_err("two runs never sit over the budget together");
        assert!(error.contains("over the archive budget"), "{error}");
    }

    #[test]
    fn one_restored_run_larger_than_the_budget_is_the_state_a_session_reaches() {
        let held =
            ExecutedDeckArchive::restore(vec![deck_of(3, &"x".repeat(MAX_RETAINED_BYTES + 1), 1)])
                .expect(
                    "the newest run is never evicted for size, so it can be alone and oversized",
                );
        assert!(held.get(3).is_some());
    }

    #[test]
    fn a_restored_archive_refuses_a_shape_retention_could_not_have_produced() {
        let error = ExecutedDeckArchive::restore(vec![ExecutedDeck {
            run_id: 5,
            points: Vec::new(),
        }])
        .expect_err("an empty record reports a held deck and then shows nothing");
        assert!(error.contains("holds no point"), "{error}");

        let error = ExecutedDeckArchive::restore(vec![
            deck_of(6, "first\n.end\n", 1),
            deck_of(6, "second\n.end\n", 1),
        ])
        .expect_err("retaining a run twice replaces it, so two records cannot both exist");
        assert!(error.contains("more than one executed deck"), "{error}");
    }

    #[test]
    fn re_running_the_same_run_identity_replaces_rather_than_duplicates() {
        let mut archive = ExecutedDeckArchive::default();
        archive.retain(deck_of(7, "first\n.end\n", 1));
        archive.retain(deck_of(7, "second\n.end\n", 1));
        assert_eq!(archive.runs.len(), 1);
        assert_eq!(
            archive
                .get(7)
                .and_then(|deck| deck.point(0))
                .map(|point| point.deck.text())
                .as_deref(),
            Some("second\n.end\n")
        );
    }
}
