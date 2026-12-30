//! Schematic undo and redo.
//!
//! Snapshot-based history over the schematic document. The stack is bounded,
//! and a snapshot is taken at the commit boundary of an operation rather
//! than per mutation, so one user action is one undo step.

use super::*;

use crate::state::LibraryManager;
use rspice_design::schematic::owned::{PreparedBaseline, TakenStep};

impl SchematicState {
    /// Restore document history while updating editor invalidation and selection.
    pub fn apply_snapshot(&mut self, snapshot: &super::super::undo_history::SchematicSnapshot) {
        self.design.apply_snapshot(snapshot);
        self.session.is_dirty = true;
        self.session.editor.selection.clear();
    }

    // =========================================================================
    // Undo/Redo System (Commercial-Grade Transaction-Based)
    // =========================================================================

    /// Initialize undo history
    ///
    /// This should be called once at startup or after loading a file.
    /// Establishes the baseline for the undo system.
    pub fn init_undo_history(&mut self) {
        self.design.initialize_history();
        self.session.operation_cancel = None;
    }

    /// Begin an undoable operation
    ///
    /// Call this BEFORE modifying state. Captures current state as the
    /// "before" snapshot. Must be followed by `end_operation()`.
    ///
    /// # Example
    /// ```ignore
    /// state.begin_operation("Add resistor R1");
    /// state.add_component(ComponentType::Resistor, Point::new(10, 20));
    /// state.end_operation();
    /// ```
    pub fn begin_operation(&mut self, description: impl Into<String>) {
        self.begin_prepared_operation(None, description);
    }

    /// Copy the baseline an operation beginning now would capture, before
    /// it is known that one will: see [`Self::begin_prepared_operation`].
    pub fn prepare_operation(&self) -> PreparedBaseline {
        self.design.prepare_operation()
    }

    /// [`Self::begin_operation`], with the baseline [`Self::prepare_operation`]
    /// copied earlier. The copy stands in for a fresh capture only while the
    /// document is unchanged since; otherwise the document is captured now.
    pub fn begin_prepared_operation(
        &mut self,
        prepared: Option<PreparedBaseline>,
        description: impl Into<String>,
    ) {
        if !self.design.history().is_initialized() {
            self.init_undo_history();
        }
        let previous = self.design.pending_operation_id();
        let operation_id = self.design.begin_prepared_operation(prepared, description);
        if previous != Some(operation_id) {
            self.session.operation_cancel =
                Some(super::super::undo_history::OperationCancelState::capture(
                    operation_id,
                    &self.session.editor.selection,
                    self.session.is_dirty,
                ));
        }
    }

    /// End an undoable operation
    ///
    /// Call this AFTER modifying state. Compares before/after and creates
    /// an undo entry only if state actually changed.
    ///
    /// # Returns
    /// `true` if an undo entry was created, `false` if nothing changed.
    pub fn end_operation(&mut self) -> bool {
        let operation_id = self.design.pending_operation_id();
        let committed = self.design.end_operation();
        if committed {
            self.session.is_dirty = true;
        }
        if self.design.pending_operation_id().is_none()
            && let Some(cancel) = self.session.operation_cancel.take()
            && Some(cancel.operation_id()) == operation_id
            && !committed
        {
            self.session.is_dirty = cancel.was_dirty();
        }
        committed
    }

    /// Reconcile a synchronous design edit with the editor's dirty state.
    pub(in crate::state::schematic) fn finish_document_edit(&mut self, committed: bool) {
        if committed || self.design.pending_operation_id().is_some() {
            self.session.is_dirty = true;
        }
        if self.design.pending_operation_id().is_none() {
            self.session.operation_cancel = None;
        }
    }

    /// Monotonic count of committed content changes: every `end_operation`
    /// that created an entry, plus every applied undo or redo. The cheap
    /// "did this document change since I last looked" signal.
    pub fn content_version(&self) -> u64 {
        self.design.content_version()
    }

    /// [`Self::content_version`] for something begun on the drawing here,
    /// which goes on when others only drew elsewhere on it.
    pub fn own_content_version(&self) -> u64 {
        self.design.own_content_version()
    }

    /// Restore a pending operation's baseline without creating an undo entry.
    ///
    /// Use this if an operation was started but then cancelled (e.g., user
    /// pressed Escape during drag).
    pub fn cancel_operation(&mut self) -> bool {
        let Some(cancelled) = self.design.cancel_operation() else {
            return false;
        };
        self.reconcile_cancelled_operation(cancelled);
        true
    }

    /// Apply editor restoration after the design owner cancels an operation.
    pub(crate) fn reconcile_cancelled_operation(
        &mut self,
        cancelled: rspice_design::schematic::owned::CancelledOperation,
    ) {
        if let Some(repaired) = cancelled.repaired {
            self.session.is_dirty = true;
            self.session.editor.selection.clear();
            self.session.editor.snap_engine.grid_size = self.design.document().grid_size;
            self.remove_stale_runtime_references(&repaired);
        }
        if let Some(cancel) = self.session.operation_cancel.take()
            && cancel.operation_id() == cancelled.operation_id
        {
            cancel.restore(self);
        }
    }

    /// Convenience method for simple undoable operations
    ///
    /// Wraps begin_operation/operation/end_operation in a single call.
    ///
    /// # Example
    /// ```ignore
    /// state.with_undo("Add component", |s| {
    ///     s.add_component(ComponentType::Resistor, Point::new(10, 20));
    /// });
    /// ```
    pub fn with_undo<F>(&mut self, description: impl Into<String>, operation: F) -> bool
    where
        F: FnOnce(&mut Self),
    {
        // Backstop for read-only views: the UI layers refuse with a console
        // line; anything that slips through is silently skipped here.
        if self.session.read_only {
            return false;
        }
        self.begin_operation(description);
        operation(self);
        self.end_operation()
    }

    /// Commit an undo entry whose "before" snapshot was captured earlier —
    /// used by editing sessions (inspector text fields) that apply changes
    /// live but record one entry when the session ends, instead of two
    /// full-design snapshots per keystroke.
    ///
    /// Creates an entry only if state changed since the snapshot.
    pub fn commit_undo_from(
        &mut self,
        before: super::super::undo_history::SchematicSnapshot,
        description: impl Into<String>,
    ) -> bool {
        if !self.design.history().is_initialized() {
            self.init_undo_history();
        }
        self.design.begin_operation_from(before, description);
        self.end_operation()
    }

    /// Undo the last operation
    ///
    /// Returns `true` if undo was successful, `false` if nothing to undo.
    pub fn undo(&mut self) -> bool {
        self.take_step(true).is_some()
    }

    /// Redo the last undone operation
    ///
    /// Returns `true` if redo was successful, `false` if nothing to redo.
    pub fn redo(&mut self) -> bool {
        self.take_step(false).is_some()
    }

    /// Undo the last operation, or redo the last one undone. `None` with
    /// nothing to undo or redo.
    pub fn take_step(&mut self, undo: bool) -> Option<TakenStep> {
        let step = if undo {
            self.design.undo()
        } else {
            self.design.redo()
        }?;
        self.session.is_dirty = true;
        self.session.editor.snap_engine.grid_size = self.design.document().grid_size;
        self.remove_stale_runtime_references(&step.repair);
        self.keep_standing_parts_selected();
        Some(step)
    }

    /// Keep the parts selected that the step of Undo or Redo leaves
    /// standing, and nothing else: a value taken back stays in view in the
    /// inspector with its part, and a command that acts on the selection
    /// acts on what it acted on before.
    fn keep_standing_parts_selected(&mut self) {
        let selected = &self.session.editor.selection.components;
        let standing = if selected.is_empty() {
            Vec::new()
        } else {
            let parts = self
                .design
                .document()
                .components
                .iter()
                .map(|part| part.id)
                .collect::<std::collections::HashSet<_>>();
            selected
                .iter()
                .copied()
                .filter(|id| parts.contains(id))
                .collect()
        };
        let selection = &mut self.session.editor.selection;
        selection.clear();
        for id in standing {
            selection.select_component(id);
        }
    }

    /// Check if undo is available
    pub fn can_undo(&self) -> bool {
        self.history().can_undo()
    }

    /// Check if redo is available
    pub fn can_redo(&self) -> bool {
        self.history().can_redo()
    }

    /// Get description of the next undo operation
    #[cfg(any(test, feature = "test-support"))]
    pub fn undo_description(&self) -> Option<&str> {
        self.history().undo_description()
    }

    /// Clear undo history
    #[cfg(any(test, feature = "test-support"))]
    pub fn clear_undo_history(&mut self) {
        self.design.clear_history();
        self.session.operation_cancel = None;
    }

    /// Check if an operation is currently pending
    pub fn has_pending_operation(&self) -> bool {
        self.design.pending_operation_id().is_some()
    }

    pub fn pending_operation_id(&self) -> Option<u64> {
        self.design.pending_operation_id()
    }

    /// Re-check every hierarchical placement in this document against the
    /// project's live cell catalog, and report the masters that are gone.
    ///
    /// A placement carries a copy of its master's netlist identity so an
    /// instance card can be emitted without opening the master. That copy is
    /// what lets a placement whose cell was deleted keep behaving as though
    /// the cell were still there — including when an undo restores a placement
    /// the reader had already removed. Dropping the copy is what unresolved
    /// means here: the placement stays drawn, keeps the terminals its wires
    /// are attached to, and keeps naming the master it wants, but nothing can
    /// netlist it again until that master exists.
    ///
    /// Only a project cell can go missing this way. An executable binding
    /// resolves against the running engine, and a binding into a library this
    /// project does not hold was never answered by the cell catalog at all.
    pub fn revalidate_instance_bindings(&mut self, libraries: &LibraryManager) -> Vec<String> {
        self.design
            .revalidate_instance_bindings(libraries.catalog())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SchematicGridPitch;

    fn assert_grid_pitch_contract(state: &SchematicState, pitch: SchematicGridPitch) {
        let expected = pitch.canvas_grid_size();
        assert_eq!(state.design.document().document_policy.grid_pitch, pitch);
        assert_eq!(state.design.document().grid_size, expected);
        assert_eq!(state.session.editor.snap_engine.grid_size, expected);
    }

    #[test]
    fn content_version_advances_exactly_on_commits_undo_and_redo() {
        let mut state = SchematicState::default();
        state.init_undo_history();
        let baseline = state.content_version();

        assert!(state.with_undo("change schematic grid pitch", |schematic| {
            schematic
                .design
                .document_mut_for_test()
                .document_policy
                .grid_pitch = SchematicGridPitch::Mm1_25;
            schematic.design.document_mut_for_test().grid_size =
                SchematicGridPitch::Mm1_25.canvas_grid_size();
            schematic.session.editor.snap_engine.grid_size =
                SchematicGridPitch::Mm1_25.canvas_grid_size();
        }));
        assert_eq!(state.content_version(), baseline + 1);

        // An operation that changes nothing commits nothing and moves nothing.
        assert!(!state.with_undo("no-op", |_| {}));
        assert_eq!(state.content_version(), baseline + 1);

        assert!(state.undo());
        assert_eq!(state.content_version(), baseline + 2);
        assert!(state.redo());
        assert_eq!(state.content_version(), baseline + 3);
    }

    #[test]
    fn grid_pitch_undo_and_redo_reconcile_every_schematic_runtime_owner() {
        let mut state = SchematicState::default();
        state.init_undo_history();
        assert_grid_pitch_contract(&state, SchematicGridPitch::Mm2_5);

        assert!(state.with_undo("change schematic grid pitch", |schematic| {
            schematic
                .design
                .document_mut_for_test()
                .document_policy
                .grid_pitch = SchematicGridPitch::Mm1_25;
            schematic.design.document_mut_for_test().grid_size =
                SchematicGridPitch::Mm1_25.canvas_grid_size();
            schematic.session.editor.snap_engine.grid_size =
                SchematicGridPitch::Mm1_25.canvas_grid_size();
        }));
        assert_grid_pitch_contract(&state, SchematicGridPitch::Mm1_25);

        assert!(state.undo());
        assert_grid_pitch_contract(&state, SchematicGridPitch::Mm2_5);

        assert!(state.redo());
        assert_grid_pitch_contract(&state, SchematicGridPitch::Mm1_25);
    }
}
