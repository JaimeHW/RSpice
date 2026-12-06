//! What the History page lists: the project's checkpoints and the damaged
//! ones set aside, each as one row of its table.

use std::sync::Arc;

use crate::ui::widgets::table::{RowKey, TableState};

/// What a History row is, which its Kind column says and its kind filter
/// picks: a checkpoint, or a damaged one set aside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryKind {
    Checkpoint,
    SetAside,
}

impl HistoryKind {
    /// Every kind, in the order the kind filter offers them.
    pub const ALL: [Self; 2] = [Self::Checkpoint, Self::SetAside];

    /// The kind as a row's Kind column says it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Checkpoint => "Checkpoint",
            Self::SetAside => "Set aside",
        }
    }

    /// The kind as the kind filter offers it: the rows of that kind.
    pub const fn plural(self) -> &'static str {
        match self {
            Self::Checkpoint => "Checkpoints",
            Self::SetAside => "Set aside",
        }
    }
}

/// The History page between frames: what its filter and kind let through,
/// its table, and its rows, built only when what they were built from moves.
#[derive(Debug, Clone, Default)]
pub struct HistoryPageState {
    pub(crate) filter: String,
    /// The one kind the table lists; none for every kind.
    pub(crate) kind: Option<HistoryKind>,
    /// The table's selection, sort, widths and sideways scroll.
    pub(crate) table: TableState,
    /// The table had the keyboard on its last frame.
    pub(crate) focused: bool,
    /// The table's rows and what they were built from.
    pub(crate) listed: Option<(HistoryListSource, HistoryList)>,
}

/// What the table's rows were built from: the catalog as its fingerprint,
/// the filter and the kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryListSource {
    pub(crate) catalog: u64,
    pub(crate) filter: String,
    pub(crate) kind: Option<HistoryKind>,
}

/// One row of the History table, newest first: a checkpoint or a damaged one
/// set aside, with what its cells say.
#[derive(Debug, Clone)]
pub(crate) struct HistoryRow {
    pub(crate) key: String,
    pub(crate) kind: HistoryKind,
    pub(crate) made_unix_ms: Option<u64>,
    pub(crate) when: String,
    pub(crate) change: String,
    pub(crate) subject: String,
    pub(crate) revision: String,
    pub(crate) pinned: bool,
    pub(crate) note: String,
    /// Why a damaged checkpoint was set aside, in a few words.
    pub(crate) status: String,
    /// The same, in a sentence that says what to do about it.
    pub(crate) detail: String,
}

/// Every row the page has and the ones its filter and kind let through, by
/// index, with their keys; and the kinds the page has rows of.
#[derive(Debug, Clone)]
pub(crate) struct HistoryList {
    pub(crate) rows: Arc<[HistoryRow]>,
    pub(crate) visible: Arc<[usize]>,
    pub(crate) keys: Arc<[RowKey]>,
    pub(crate) kinds: Arc<[HistoryKind]>,
    /// Moves whenever a row's words do, so the table reads its rows once
    /// per change rather than on every frame it is sorted.
    pub(crate) revision: u64,
}

impl HistoryList {
    pub(crate) fn row(&self, key: &str) -> Option<&HistoryRow> {
        self.rows.iter().find(|row| row.key == key)
    }
}

/// The key a damaged checkpoint's row goes by: its label, which no
/// checkpoint identity can be.
pub(crate) fn set_aside_key(label: &str) -> String {
    format!("set-aside:{label}")
}
