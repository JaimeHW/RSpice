//! Probes that knowingly diverge from their Xyce gold file.
//!
//! `tests/xyce/known-divergences.tsv` names, per deck, the printed probes
//! whose gold values RSpice knowingly does not reproduce, each with its
//! reason:
//!
//! ```text
//! <corpus-relative deck path>\t<reason> !diverges=<probe>[,<probe>...]
//! ```
//!
//! The deck's point-by-point transient comparison skips exactly those columns
//! while it walks the rows, so they neither fail the deck nor use up its
//! mismatch budget. Every other column is compared with the gold file as
//! before. A row fails its deck when a named probe is not printed, when a
//! named probe matches its gold file again, or when the deck's run never
//! makes a point-by-point transient comparison. A malformed row, or one that
//! names a deck missing from the corpus, fails every deck. So a row cannot
//! outlive its cause.

use super::*;
use crate::suites::manifest_note::trace_list;
use std::cell::RefCell;

pub(super) const KNOWN_DIVERGENCES_FILE: &str = "known-divergences.tsv";
/// Names the probes a row exempts.
const DIVERGES_MARKER: &str = "!diverges=";

/// The probes the running deck's row exempts, and whether a point-by-point
/// comparison has applied them.
struct ActiveDivergence {
    probes: Vec<String>,
    applied: bool,
}

thread_local! {
    /// Thread-local for the reason the grid-alignment observation is: the
    /// comparison that applies the row sits many calls below the funnel that
    /// knows the deck, and `XyceTestRunner` is shared as `&self`.
    static ACTIVE_KNOWN_DIVERGENCE: RefCell<Option<ActiveDivergence>> =
        const { RefCell::new(None) };
}

/// Start a deck's run with the probes its row exempts, if it has one.
pub(super) fn begin_known_divergence(probes: Option<Vec<String>>) {
    ACTIVE_KNOWN_DIVERGENCE.with(|active| {
        *active.borrow_mut() = probes.map(|probes| ActiveDivergence {
            probes,
            applied: false,
        });
    });
}

/// End a deck's run: whether a comparison applied its row, or `None` when
/// the deck has no row.
pub(super) fn finish_known_divergence() -> Option<bool> {
    ACTIVE_KNOWN_DIVERGENCE.with(|active| active.borrow_mut().take().map(|row| row.applied))
}

/// The probes the running deck's row exempts; empty without a row.
pub(super) fn known_divergence_probes() -> Vec<String> {
    ACTIVE_KNOWN_DIVERGENCE.with(|active| {
        active
            .borrow()
            .as_ref()
            .map(|row| row.probes.clone())
            .unwrap_or_default()
    })
}

/// Note that a point-by-point comparison applied the running deck's row.
pub(super) fn record_known_divergence_applied() {
    ACTIVE_KNOWN_DIVERGENCE.with(|active| {
        if let Some(row) = active.borrow_mut().as_mut() {
            row.applied = true;
        }
    });
}

impl XyceTestRunner {
    /// Read `known-divergences.tsv` under `root`. A corpus without the file
    /// has no known divergences.
    pub(super) fn load_known_divergences(
        root: &Path,
    ) -> Result<BTreeMap<String, Vec<String>>, String> {
        let path = root.join(KNOWN_DIVERGENCES_FILE);
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
        };
        Self::parse_known_divergences(&content, |deck| {
            root.join(deck.replace('/', std::path::MAIN_SEPARATOR_STR))
                .is_file()
        })
    }

    /// Parse the rows of `known-divergences.tsv`, keyed by the deck's
    /// manifest key. `deck_exists` says whether a row's deck is in the corpus.
    pub(super) fn parse_known_divergences(
        content: &str,
        deck_exists: impl Fn(&str) -> bool,
    ) -> Result<BTreeMap<String, Vec<String>>, String> {
        let mut rows = BTreeMap::new();
        for (index, raw) in content.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = |error: String| format!("{KNOWN_DIVERGENCES_FILE}:{}: {error}", index + 1);
            let Some((deck, note)) = line.split_once('\t') else {
                return Err(at(format!(
                    "expected <deck>\\t<reason> {DIVERGES_MARKER}<probe>[,<probe>...]"
                )));
            };
            let deck = deck.trim();
            let Some(probes) = trace_list(note, DIVERGES_MARKER).map_err(at)? else {
                return Err(at(format!("{deck} names no {DIVERGES_MARKER}<probe>")));
            };
            if !note
                .split_whitespace()
                .any(|token| !token.starts_with(DIVERGES_MARKER))
            {
                return Err(at(format!("{deck} gives no reason")));
            }
            if !deck_exists(deck) {
                return Err(at(format!("{deck} is not a deck in the corpus")));
            }
            if rows
                .insert(Self::normalize_manifest_key(deck), probes)
                .is_some()
            {
                return Err(at(format!("{deck} has a second row")));
            }
        }
        Ok(rows)
    }
}
