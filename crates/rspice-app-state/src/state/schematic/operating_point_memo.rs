//! The values of a run the canvas letters, kept across frames while what
//! they were read from stands still.
//!
//! Placing a badge joins every solved node to the run's geometry and then to
//! what the active sheet draws. That join changes only when the run, the
//! drawing, the sheet or the occurrence does, so a steady frame reuses it and
//! only positions the text.

use std::sync::Arc;

use rspice_results::run_history::RunHistoryRevision;
use rspice_schematic_editor::view::scene::{
    BadgeLayoutMemo, OperatingPointCanvasAnnotation, SolvedValues,
};

/// What the nets' values were read from: the kept runs, by the revision that
/// any change to them moves, and a hash of the rest.
#[derive(Debug, Clone, PartialEq)]
pub struct ValuesKey {
    pub runs: RunHistoryRevision,
    pub rest: u64,
}

/// The nets' values with what they were read from, and all the canvas letters
/// now: the same values, with those of the selection.
///
/// It also holds where the canvas last placed the badges. Placing them
/// against each other and against every label, name and body on the sheet
/// is quadratic; the layout is reused while its inputs, compared by content,
/// stand still.
#[derive(Clone, Default)]
pub struct OperatingPointMemo {
    nets: Option<(ValuesKey, Arc<Vec<OperatingPointCanvasAnnotation>>)>,
    shown: Option<(u64, SolvedValues)>,
    /// The nets' values answer for the drawing as it is, or as it was when
    /// the gesture now under way began.
    answers: bool,
    layout: BadgeLayoutMemo,
}

impl std::fmt::Debug for OperatingPointMemo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OperatingPointMemo")
            .field(
                "badges",
                &self.nets.as_ref().map(|(_, badges)| badges.len()),
            )
            .finish()
    }
}

impl OperatingPointMemo {
    /// The nets' values read from `key`, if they are held.
    pub fn current(&self, key: &ValuesKey) -> Option<&Arc<Vec<OperatingPointCanvasAnnotation>>> {
        self.nets
            .as_ref()
            .filter(|(held, _)| held == key)
            .map(|(_, badges)| badges)
    }

    /// The nets' values a gesture that is under way leaves standing: those
    /// of the drawing it began on.
    pub fn standing(&self) -> Option<&Arc<Vec<OperatingPointCanvasAnnotation>>> {
        self.nets
            .as_ref()
            .filter(|_| self.answers)
            .map(|(_, badges)| badges)
    }

    /// Say whether the nets' values held answer for the drawing: not once a
    /// frame has lettered none, and so asked for none.
    pub fn set_answers(&mut self, answers: bool) {
        self.answers = answers;
    }

    pub fn store(&mut self, key: ValuesKey, badges: Arc<Vec<OperatingPointCanvasAnnotation>>) {
        self.nets = Some((key, badges));
        self.answers = true;
    }

    /// What the canvas letters now.
    pub fn shown(&self) -> Option<&SolvedValues> {
        self.shown.as_ref().map(|(_, values)| values)
    }

    /// Whether the canvas letters `nets` with the selection `selection`
    /// stands for.
    pub fn shows(&self, nets: &Arc<Vec<OperatingPointCanvasAnnotation>>, selection: u64) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|(held, values)| *held == selection && Arc::ptr_eq(&values.nets, nets))
    }

    pub fn show(&mut self, selection: u64, values: SolvedValues) {
        self.shown = Some((selection, values));
    }

    /// Letter nothing: no run answers for the drawing in front.
    pub fn clear(&mut self) {
        self.nets = None;
        self.shown = None;
    }

    /// Where the canvas holds the badges' last layout.
    pub const fn layout(&self) -> &BadgeLayoutMemo {
        &self.layout
    }
}
