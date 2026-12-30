//! The armed Move or Stretch preview, kept across frames while the transform
//! and what it acts on stand still.
//!
//! A preview applies the transform to a copy of the whole document and then
//! compares the copy with the original. Done every frame, that was a deep
//! copy and a full comparison per repaint while the pointer rested.

use std::sync::Arc;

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

#[derive(Clone, Default)]
pub struct TransformPreviewMemo {
    entry: Option<(TransformPreviewKey, TransformPreviewOutcome)>,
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
