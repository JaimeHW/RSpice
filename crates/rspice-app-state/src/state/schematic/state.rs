//! Schematic State
//!
//! Main state container for the schematic editor.

use rspice_schematic_editor::session::EditorSession;
use std::path::PathBuf;

#[cfg(test)]
use rspice_design::schematic::identity::SchematicIdentity;
use serde::{Deserialize, Serialize};

use super::bus::{Bus, BusTap};
use super::clipboard::ClipboardData;
use super::component::{Component, LibraryCellInstance};
use super::component_type::ComponentType;
#[cfg(test)]
use super::design_note::DesignNote;
use super::document::SchematicDocument;
#[cfg(test)]
use super::documentation_shape::DocumentationShape;
#[cfg(test)]
use super::net_label::{Junction, NetLabel};
#[cfg(test)]
use super::rotation::Rotation;
use super::selection::Selection;
#[cfg(test)]
use super::snap::SnapEngine;
use super::tool::Tool;
use rspice_design::schematic::automatic_nets::AutomaticNets;
#[cfg(test)]
use rspice_design::schematic::wire::Wire;
use rspice_design_model::Point;

mod components;
mod editor_ops;
mod hierarchy_ops;
mod identity;
mod junction_ops;
mod selection_ops;
#[cfg(test)]
mod serialization_tests;
mod stimulus_placement;
mod undo;
mod viewport;

use editor_ops::TurnRow;
pub use editor_ops::{
    ActiveSheetTopology, SheetDocuments, SheetMembership, SymbolChange, UnfollowedWiring,
};
pub(crate) use editor_ops::{InterfaceRefusal, master_interface_of};
pub use stimulus_placement::PendingStimulusPlacement;

// =============================================================================
// Constants
// =============================================================================

pub use rspice_design::schematic::movement::{
    DragRubberBand, MoveSelectionError, MoveSelectionMode,
};

pub use rspice_design::schematic::stretch::{
    StretchOrthogonalPolicy, StretchSelectionError, StretchTarget,
};

// =============================================================================
// SchematicState
// =============================================================================

/// Schematic editor state over one persisted design document.
#[derive(Debug, Clone)]
pub struct SchematicState {
    pub(in crate::state::schematic) design: rspice_design::schematic::owned::Schematic,

    pub session: SchematicSession,
}

/// Borrow a stored design with the session belonging to the same document.
#[derive(Clone, Copy)]
pub struct SchematicEditorRef<'a> {
    pub design: &'a rspice_design::schematic::owned::Schematic,
    pub(crate) session: Option<&'a SchematicSession>,
}

impl<'a> SchematicEditorRef<'a> {
    pub fn document(&self) -> &'a SchematicDocument {
        self.design.document()
    }

    pub fn clone_editor(&self) -> SchematicState {
        self.with_design(self.design.clone())
    }

    pub(crate) fn with_design(
        self,
        design: rspice_design::schematic::owned::Schematic,
    ) -> SchematicState {
        SchematicState::from_parts(design, self.session.cloned().unwrap_or_default())
    }

    pub fn is_dirty(&self) -> bool {
        self.session.is_some_and(|session| session.is_dirty)
    }

    pub(crate) fn read_only(&self) -> bool {
        self.session.is_some_and(|session| session.read_only)
    }
}

impl AsRef<SchematicDocument> for SchematicEditorRef<'_> {
    fn as_ref(&self) -> &SchematicDocument {
        self.document()
    }
}

/// Exclusive editor access to a stored design and its per-document session.
/// Both values return to their borrowed slots when editing ends, including unwind.
pub struct SchematicEditorMut<'a> {
    pub editor: SchematicState,
    design: &'a mut rspice_design::schematic::owned::Schematic,
    session: &'a mut SchematicSession,
}

impl Drop for SchematicEditorMut<'_> {
    fn drop(&mut self) {
        std::mem::swap(self.design, &mut self.editor.design);
        std::mem::swap(self.session, &mut self.editor.session);
    }
}

impl SchematicState {
    pub fn editor_ref(&self) -> SchematicEditorRef<'_> {
        SchematicEditorRef {
            design: &self.design,
            session: Some(&self.session),
        }
    }

    pub(crate) fn from_parts(
        design: rspice_design::schematic::owned::Schematic,
        session: SchematicSession,
    ) -> Self {
        Self { design, session }
    }

    pub fn into_parts(self) -> (rspice_design::schematic::owned::Schematic, SchematicSession) {
        (self.design, self.session)
    }

    pub(crate) fn borrow_parts<'a>(
        design: &'a mut rspice_design::schematic::owned::Schematic,
        session: &'a mut SchematicSession,
    ) -> SchematicEditorMut<'a> {
        let editor = Self::from_parts(std::mem::take(design), std::mem::take(session));
        SchematicEditorMut {
            editor,
            design,
            session,
        }
    }
}

/// App bookkeeping around the per-document editor session.
#[derive(Debug, Clone, Default)]
pub struct SchematicSession {
    pub editor: EditorSession,

    /// Current schematic file path (for save without dialog)
    pub current_file: Option<PathBuf>,

    /// The digest of `current_file` as this window last read or wrote it:
    /// what a save may replace without asking.
    pub file_digest: Option<rspice_vocabulary::product::ContentDigest>,

    /// Flag indicating unsaved changes (runtime state, not persisted)
    pub is_dirty: bool,

    /// The open view belongs to a read-only library — inspection only.
    /// Set by the workspace loader; every edit path refuses while it holds.
    pub read_only: bool,

    /// Flag indicating the undo history should be reset (e.g., after loading a file).
    /// Set to true when a file is loaded, cleared after history is reset.
    pub needs_history_reset: bool,

    /// Editor selection and dirty baseline for the current document transaction.
    pub(in crate::state::schematic) operation_cancel:
        Option<super::undo_history::OperationCancelState>,

    /// The topology version the numbers of the unnamed nets were kept at.
    pub(crate) net_numbers_kept_at: Option<u64>,

    /// The turns and flips made one after another of what is selected.
    pub(in crate::state::schematic) turn_row: Option<Box<TurnRow>>,

    // The canvas memos below are boxed: together they are over a kilobyte,
    // and the session sits inline in the application root, which test
    // fixtures move by value under a 40 KiB stack budget.
    /// The canvas's resolved symbols, kept while what they resolve from
    /// stands still.
    pub symbol_context: Box<super::symbol_context_cache::SymbolContextCache>,

    /// What the canvas last painted of the drawing, kept while what it was
    /// painted from stands still.
    pub painted: Box<rspice_schematic_editor::view::scene::SceneMemo>,

    /// The canvas's operating-point voltage badges, kept while what they are
    /// read from stands still.
    pub operating_point_badges: Box<super::operating_point_memo::OperatingPointMemo>,

    /// The armed Move or Stretch preview, kept while its inputs stand still.
    pub transform_preview: Box<super::transform_preview_memo::TransformPreviewMemo>,

    /// The sheet's overflow advisories, kept while the drawing and the sheet
    /// stand still.
    pub overflow_summary: Box<super::overflow_memo::OverflowSummaryMemo>,
}

impl Default for SchematicState {
    fn default() -> Self {
        Self::from_document(SchematicDocument::default())
    }
}

impl SchematicState {
    /// Read-only access to persisted schematic content.
    pub fn document(&self) -> &SchematicDocument {
        self.design.document()
    }

    /// See [`rspice_design::schematic::owned::Schematic::keep_automatic_nets`].
    pub(crate) fn keep_automatic_nets(&mut self, automatic_nets: &AutomaticNets) {
        self.design.keep_automatic_nets(automatic_nets);
    }

    pub fn document_and_editor(&mut self) -> (&SchematicDocument, &mut EditorSession) {
        (self.design.document(), &mut self.session.editor)
    }

    /// Fixtures can model invalid or externally changed content without a
    /// mutable document accessor in production.
    #[cfg(any(test, feature = "test-support"))]
    pub fn document_mut_for_test(&mut self) -> &mut SchematicDocument {
        self.design.document_mut_for_test()
    }

    /// Create fresh editor state around an owned document. Saved-file loading
    /// retains its separate legacy runtime defaults in Deserialize.
    pub fn from_document(document: SchematicDocument) -> Self {
        let mut session = SchematicSession::default();
        session.editor.snap_engine.grid_size = document.grid_size;
        Self {
            design: rspice_design::schematic::owned::Schematic::from_document(document),
            session,
        }
    }
}

// Delegate the design owner's wire layout without copying content. Runtime
// fields retain their original serde(skip) defaults when loading saved data.
impl Serialize for SchematicState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.design.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SchematicState {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self {
            design: rspice_design::schematic::owned::Schematic::deserialize(deserializer)?,
            session: SchematicSession::default(),
        })
    }
}

impl SchematicState {
    /// Reconcile every in-document runtime projection of the authoritative
    /// project-portable grid pitch.
    ///
    /// Call this after restoring history or installing session-owned snap
    /// target preferences into a newly activated document.
    pub fn reconcile_grid_pitch_runtime(&mut self) {
        let grid_size = self.design.reconcile_grid_pitch();
        self.session.editor.snap_engine.grid_size = grid_size;
    }
}

impl SchematicState {
    pub fn history(&self) -> &rspice_design::schematic::history::SchematicHistory {
        self.design.history()
    }
    pub(crate) fn clear_schematic_redo(&mut self) {
        self.design.clear_redo();
    }
    /// Drop every undo step as old as `horizon` or older, the newest step
    /// the project's history dropped.
    pub(crate) fn forget_steps_through(&mut self, horizon: crate::state::UndoSequence) {
        self.design.forget_steps_through(horizon);
    }
    pub fn set_live_sheet_assignments(
        &mut self,
        assignments: std::collections::BTreeMap<u64, crate::state::SheetId>,
    ) {
        self.design.set_live_sheet_assignments(assignments);
    }
    pub fn take_restored_sheet_assignments(
        &mut self,
    ) -> std::collections::BTreeMap<u64, crate::state::SheetId> {
        self.design.take_restored_sheet_assignments()
    }
    pub fn set_pending_was_dirty(&mut self, was_dirty: bool) {
        if let Some(cancel) = &mut self.session.operation_cancel
            && Some(cancel.operation_id()) == self.design.pending_operation_id()
        {
            cancel.set_was_dirty(was_dirty);
        }
    }
}

impl AsRef<SchematicDocument> for SchematicState {
    fn as_ref(&self) -> &SchematicDocument {
        self.document()
    }
}
