//! The armed Move or Stretch preview, kept across frames while the transform
//! and what it acts on stand still.
//!
//! A preview applies the transform to a copy of the whole document and then
//! compares the copy with the original. Done every frame, that was a deep
//! copy and a full comparison per repaint while the pointer rested.
//! [`PreviewPace`] says when what the pointer carries is previewed at all.

use std::sync::Arc;
use std::time::Duration;

use rspice_design::schematic::{
    component_edit::SelectionTransform,
    movement::MoveSelectionMode,
    selection::Selection,
    stretch::{StretchOrthogonalPolicy, StretchTarget},
};
use rspice_design_model::Point;
use rspice_schematic_editor::session::drawing_inputs::DrawingInputs;
use rspice_schematic_editor::view::preview::TransformCandidateDiff;

/// Everything one transform preview was computed from.
#[derive(Debug, Clone, PartialEq)]
pub enum TransformPreviewKey {
    Move {
        delta: Point,
        mode: MoveSelectionMode,
        /// The turns and flips the Move carries, in the order pressed.
        turns: Vec<SelectionTransform>,
        /// Boxed: a selection is many times the size of a stretch target.
        selection: Box<Selection>,
        drawing: DrawingInputs,
    },
    Stretch {
        delta: Point,
        target: StretchTarget,
        policy: StretchOrthogonalPolicy,
        drawing: DrawingInputs,
    },
}

/// What the preview found: the changes to paint, `None` when the transform
/// would change nothing, or why it is refused.
pub type TransformPreviewOutcome = Result<Option<Arc<TransformCandidateDiff>>, String>;

/// How long the pointer rests before a slow preview is worked out where it
/// is, in seconds.
const RESTS_S: f64 = 0.1;

/// A preview that takes no longer is worked out at every step of the pointer.
const KEEPS_UP: Duration = Duration::from_millis(30);

/// When the preview of what the pointer carries is worked out.
///
/// What a carried copy or an armed Move would leave is joined to the wires it
/// comes to on a copy of the whole drawing, which takes time that follows the
/// size of the drawing. Where that is longer than a frame, what is carried
/// follows the pointer by itself, and is joined where the pointer rests.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PreviewPace {
    /// The place the pointer last came to, and when.
    came: Option<(Point, f64)>,
    /// How long the last preview took.
    took: Duration,
}

impl PreviewPace {
    /// How long until the preview at `at`, where the pointer is at the time
    /// `now`, is to be worked out; `None` when it is to be at once.
    pub fn waits(&mut self, at: Point, now: f64) -> Option<Duration> {
        let since = match self.came {
            Some((held, since)) if held == at => since,
            _ => now,
        };
        self.came = Some((at, since));
        let rested = now - since;
        (self.took > KEEPS_UP && (0.0..RESTS_S).contains(&rested))
            .then(|| Duration::from_secs_f64(RESTS_S - rested))
    }

    /// Note that a preview took `took` to work out.
    pub fn note(&mut self, took: Duration) {
        self.took = took;
    }
}

#[derive(Clone, Default)]
pub struct TransformPreviewMemo {
    entry: Option<(TransformPreviewKey, TransformPreviewOutcome)>,
    pub pace: PreviewPace,
}

impl std::fmt::Debug for TransformPreviewMemo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TransformPreviewMemo")
            .field("key", &self.entry.as_ref().map(|(key, _)| key))
            .finish()
    }
}

impl TransformPreviewMemo {
    /// The outcome computed from exactly `key`, if it is held.
    pub fn current(&self, key: &TransformPreviewKey) -> Option<TransformPreviewOutcome> {
        self.entry
            .as_ref()
            .filter(|(held, _)| held == key)
            .map(|(_, outcome)| outcome.clone())
    }

    pub fn store(&mut self, key: TransformPreviewKey, outcome: TransformPreviewOutcome) {
        self.entry = Some((key, outcome));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preview within a frame is worked out at every step. A longer one
    /// waits until the pointer has been at one place for a moment.
    #[test]
    fn a_slow_preview_waits_for_the_pointer_to_rest() {
        let (here, there) = (Point::new(0, 0), Point::new(10, 0));
        let mut pace = PreviewPace::default();
        assert_eq!(
            pace.waits(here, 1.0),
            None,
            "the first tells how long it takes"
        );
        pace.note(Duration::from_millis(5));
        assert_eq!(pace.waits(there, 1.01), None);

        pace.note(Duration::from_millis(400));
        assert!(pace.waits(there, 1.02).is_some());
        assert!(pace.waits(here, 1.03).is_some());
        assert!(pace.waits(there, 1.12).is_some(), "it moved on");
        assert!(pace.waits(there, 1.2).is_some());
        assert_eq!(pace.waits(there, 1.23), None);
        assert_eq!(pace.waits(there, 9.0), None);
    }
}
