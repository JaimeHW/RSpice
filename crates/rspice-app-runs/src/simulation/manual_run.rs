//! The handoff between the runs of decks and the decks they ran.
//!
//! The run controller captures a deck's text, and those of the files it
//! includes, when its run starts, and keeps them as the last run of that deck
//! when the run completes. The netlist editor reads them to mark the deck's
//! lines and to name its files changed since, and the run-input
//! document shows it. Each deck has its own: what one deck ran says nothing
//! of another.
//!
//! A project change resets it together with the editor. What the last run of
//! each deck read is saved with the project's results, beside the decks its
//! runs executed, and a project opened again takes it from there
//! ([`ManualRunHandoff::recall`]); the rest is never saved.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::state::{DeckId, RevisedText};
use rspice_results::executed_deck::{DeckReading, ExecutedDeckArchive};

/// The deck run under way, and the last completed run of each deck.
#[derive(Debug, Clone, Default)]
pub struct ManualRunHandoff {
    /// The run of a deck that has started and not ended.
    pub pending: Option<PendingDeckRun>,
    /// The line that stopped the last deck run, until a deck runs again.
    pub stopped_at: Option<StoppedAt>,
    last: HashMap<DeckId, DeckRun>,
}

/// A deck's run under way.
#[derive(Debug, Clone)]
pub struct PendingDeckRun {
    pub deck: DeckId,
    /// The run's sequence.
    pub run: u64,
    /// The deck's text as the run reads it.
    pub text: RevisedText,
    /// The files it includes, as the run reads them.
    pub includes: Arc<[RunInclude]>,
}

/// The line of a deck, or of a file it includes, that a run of it failed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoppedAt {
    pub deck: DeckId,
    pub run: u64,
    /// The included file the line is in; `None` for the deck's own.
    pub include: Option<PathBuf>,
    /// The line, from 1.
    pub line: usize,
    /// What the line read as the run read it.
    pub text: String,
    /// What is wrong there.
    pub said: String,
}

impl PendingDeckRun {
    /// The line `place` names in the texts the run reads, where `said` is
    /// wrong: of the deck, whose own file is `own`, when it names no file or
    /// that one, and of an included file. A line of any other file is none.
    #[must_use]
    pub fn stopped_at(
        &self,
        place: &rspice_core::netlist::NetlistSourceLocation,
        own: Option<&Path>,
        said: &str,
    ) -> Option<StoppedAt> {
        let include = match &place.path {
            None => None,
            Some(path) => {
                // The place began a sentence, which made its first letter a
                // capital.
                let named = with_a_capital(path);
                let is = |file: &Path| same_file_path(&named, &with_a_capital(file));
                let include = self.includes.iter().find(|include| is(&include.path));
                if include.is_none() && !own.is_some_and(is) {
                    return None;
                }
                include
            }
        };
        let text = include.map_or(self.text.as_str(), |include| &include.text);
        Some(StoppedAt {
            deck: self.deck,
            run: self.run,
            include: include.map(|include| include.path.clone()),
            line: place.line,
            text: text.lines().nth(place.line.checked_sub(1)?)?.to_owned(),
            said: said.to_owned(),
        })
    }
}

/// `path` as a message shows it, its first letter a capital.
fn with_a_capital(path: &Path) -> PathBuf {
    let shown = rspice_core::display_source_path(path);
    let mut letters = shown.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(letters).collect::<String>().into()
}

/// Whether `a` and `b` name one file as a tab and the check write it: the
/// check names a file by its canonical path, which on Windows starts with
/// the verbatim prefix `\\?\` a tab's path does not, and Windows paths
/// ignore ASCII case and accept either slash. Called when drawing a frame,
/// so compare borrowed paths without querying the disk.
pub fn same_file_path(a: &Path, b: &Path) -> bool {
    // Keep UNC paths distinct from relative paths without constructing a
    // new string for the leading slashes of a verbatim UNC path.
    fn plain(path: &Path) -> (bool, &[u8]) {
        let bytes = path.as_os_str().as_encoded_bytes();
        if let Some(share) = bytes.strip_prefix(r"\\?\UNC\".as_bytes()) {
            (true, share)
        } else if let Some(local) = bytes.strip_prefix(r"\\?\".as_bytes()) {
            (false, local)
        } else if let [b'\\' | b'/', b'\\' | b'/', share @ ..] = bytes {
            (true, share)
        } else {
            (false, bytes)
        }
    }
    if !cfg!(windows) {
        return a.as_os_str() == b.as_os_str();
    }
    let (unc_a, a) = plain(a);
    let (unc_b, b) = plain(b);
    unc_a == unc_b
        && a.len() == b.len()
        && a.iter().zip(b).all(|(&x, &y)| {
            x.eq_ignore_ascii_case(&y) || matches!((x, y), (b'\\', b'/') | (b'/', b'\\'))
        })
}

/// A file a deck's run read through an include line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInclude {
    pub path: PathBuf,
    /// Its text as the run read it, shared with the run's own.
    pub text: Arc<str>,
}

/// What the last completed run of a deck left.
#[derive(Debug, Clone)]
pub struct DeckRun {
    /// The run's sequence. This is the only deck-to-run binding: the run's
    /// label, deck digest and revision are read back off that run's own
    /// receipt rather than copied here.
    pub run: u64,
    /// The deck's text as the run read it.
    pub text: RevisedText,
    /// The files it included, as the run read them.
    pub includes: Arc<[RunInclude]>,
    /// Zero-based lines of the deck edited since.
    pub edited_lines: HashSet<usize>,
    /// The included files whose text changed since, in the order the run
    /// read them.
    pub changed_files: Vec<PathBuf>,
}

impl DeckRun {
    /// The run of sequence `run`, which read `text`, with nothing of its deck
    /// edited since.
    #[must_use]
    pub fn new(run: u64, text: impl Into<RevisedText>) -> Self {
        Self {
            run,
            text: text.into(),
            includes: Arc::default(),
            edited_lines: HashSet::new(),
            changed_files: Vec::new(),
        }
    }

    /// The same run, which read `includes` through the deck's include lines.
    #[must_use]
    pub fn with_includes(mut self, includes: Arc<[RunInclude]>) -> Self {
        self.includes = includes;
        self
    }
}

/// What `run` read, as the project's results keep it for `deck`.
#[must_use]
pub fn reading_of(deck: DeckId, run: &DeckRun) -> DeckReading {
    DeckReading {
        deck: deck.as_uuid(),
        run_id: run.run,
        text: run.text.as_str().into(),
        includes: run
            .includes
            .iter()
            .map(|include| {
                (
                    include.path.display().to_string(),
                    Arc::clone(&include.text),
                )
            })
            .collect(),
    }
}

impl ManualRunHandoff {
    /// Take the last run of each of `decks` that has none here from what the
    /// project's results keep of it; whether any was taken.
    pub fn recall(
        &mut self,
        decks: impl Iterator<Item = DeckId>,
        kept: &ExecutedDeckArchive,
    ) -> bool {
        if kept.readings().is_empty() {
            return false;
        }
        let mut taken = false;
        for deck in decks {
            if self.last.contains_key(&deck) {
                continue;
            }
            let id = deck.as_uuid();
            if let Some(read) = kept.readings().iter().find(|read| read.deck == id) {
                let includes = read.includes.iter().map(|(path, text)| RunInclude {
                    path: path.into(),
                    text: Arc::clone(text),
                });
                let run = DeckRun::new(read.run_id, read.text.to_string());
                self.keep(deck, run.with_includes(includes.collect()));
                taken = true;
            }
        }
        taken
    }

    /// Keep `run` as the last run of `deck`, in place of the one before.
    pub fn keep(&mut self, deck: DeckId, run: DeckRun) {
        self.last.insert(deck, run);
    }

    /// The last completed run of `deck`; `None` for a deck that has not run.
    #[must_use]
    pub fn last_of(&self, deck: DeckId) -> Option<&DeckRun> {
        self.last.get(&deck)
    }

    pub fn last_of_mut(&mut self, deck: DeckId) -> Option<&mut DeckRun> {
        self.last.get_mut(&deck)
    }

    /// The sequence of the run of `deck` under way.
    #[must_use]
    pub fn running(&self, deck: DeckId) -> Option<u64> {
        self.pending
            .as_ref()
            .filter(|pending| pending.deck == deck)
            .map(|pending| pending.run)
    }

    /// The last run of a deck that has the sequence `run`.
    #[must_use]
    pub fn of_run(&self, run: u64) -> Option<&DeckRun> {
        self.last.values().find(|last| last.run == run)
    }

    /// The newest completed run of any deck.
    #[must_use]
    pub fn newest(&self) -> Option<&DeckRun> {
        self.last.values().max_by_key(|last| last.run)
    }

    /// Forget the runs of `deck`: it left the project.
    pub fn forget(&mut self, deck: DeckId) {
        self.last.remove(&deck);
        self.pending.take_if(|pending| pending.deck == deck);
        self.stopped_at.take_if(|stopped| stopped.deck == deck);
    }
}
