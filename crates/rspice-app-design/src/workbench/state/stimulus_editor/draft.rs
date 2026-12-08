//! Editing one stimulus, with the undo stack the instrument keys off.
//!
//! A stimulus is saved until someone edits it, and then it is a draft: a
//! working record beside the saved one, plus the history each edit pushes.
//! Dirty is a comparison — the working record differing from the saved one
//! after normalization — so a field typed back to what it was stops being an
//! edit, and no surface has to remember to clear a flag.
//!
//! Apply is the only thing that writes the library: it stores the working
//! record under the same id, makes it the saved one and clears the history.
//! Every follower reads the stimulus, so an applied edit reaches them at once.

use crate::state::stimulus_library::definition::StimulusDefinition;

/// One stimulus being edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionDraft {
    saved: StimulusDefinition,
    working: StimulusDefinition,
    history: Vec<StimulusDefinition>,
    cursor: usize,
}

impl DefinitionDraft {
    /// A clean draft of `saved`.
    #[must_use]
    pub fn new(saved: StimulusDefinition) -> Self {
        Self {
            working: saved.clone(),
            history: vec![saved.clone()],
            saved,
            cursor: 0,
        }
    }

    /// The record the library holds.
    #[must_use]
    pub const fn saved(&self) -> &StimulusDefinition {
        &self.saved
    }

    /// The record being edited.
    #[must_use]
    pub const fn working(&self) -> &StimulusDefinition {
        &self.working
    }

    /// Whether the working record differs from the saved one.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.working.normalized() != self.saved.normalized()
    }

    /// Whether there is an edit to step back over.
    #[must_use]
    pub const fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    /// Whether there is an undone edit to step forward over.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.cursor + 1 < self.history.len()
    }

    /// Change the working record. An edit that changes nothing pushes no
    /// history.
    pub fn edit(&mut self, edit: impl FnOnce(&mut StimulusDefinition)) {
        let mut next = self.working.clone();
        edit(&mut next);
        if next.normalized() == self.working.normalized() {
            self.working = next;
            return;
        }
        self.working = next;
        self.history.truncate(self.cursor + 1);
        self.history.push(self.working.clone());
        self.cursor = self.history.len() - 1;
    }

    /// Step back over one edit.
    pub fn undo(&mut self) -> bool {
        if !self.can_undo() {
            return false;
        }
        self.cursor -= 1;
        self.working = self.history[self.cursor].clone();
        true
    }

    /// Step forward over one undone edit.
    pub fn redo(&mut self) -> bool {
        if !self.can_redo() {
            return false;
        }
        self.cursor += 1;
        self.working = self.history[self.cursor].clone();
        true
    }

    /// Put the saved record back, as one undoable edit.
    pub fn revert(&mut self) {
        let saved = self.saved.clone();
        self.edit(|working| *working = saved);
    }

    /// The working record as the library will hold it: the same id, its
    /// modified time now. The caller stores it; [`Self::applied`] then makes
    /// it the saved record.
    #[must_use]
    pub fn to_apply(&self, now_unix_ms: impl FnOnce() -> u64) -> StimulusDefinition {
        let mut applied = self.working.clone();
        applied.touch(now_unix_ms);
        applied
    }

    /// The library now holds `applied`: it becomes the saved record and the
    /// history starts again from it.
    pub fn applied(&mut self, applied: StimulusDefinition) {
        self.saved = applied.clone();
        self.working = applied.clone();
        self.history = vec![applied];
        self.cursor = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ComponentType;

    fn draft() -> DefinitionDraft {
        let mut definition =
            StimulusDefinition::new("sensor_diff_1k", ComponentType::VoltageSourceSin, || 42)
                .expect("definition");
        definition.value = "0".to_owned();
        definition.params = "va=3m freq=1k".to_owned();
        DefinitionDraft::new(definition)
    }

    #[test]
    fn undo_and_redo_walk_the_edits_one_at_a_time() {
        let mut draft = draft();
        draft.edit(|working| working.params = "va=6m freq=1k".to_owned());
        draft.edit(|working| working.params = "va=9m freq=1k".to_owned());
        assert!(draft.is_dirty());

        assert!(draft.undo());
        assert_eq!(draft.working().params, "va=6m freq=1k");
        assert!(draft.undo());
        assert_eq!(draft.working().params, "va=3m freq=1k");
        assert!(!draft.is_dirty());
        assert!(!draft.undo());

        assert!(draft.redo());
        assert_eq!(draft.working().params, "va=6m freq=1k");
        assert!(draft.redo());
        assert!(!draft.redo());
        assert_eq!(draft.working().params, "va=9m freq=1k");
    }

    #[test]
    fn an_edit_that_changes_nothing_pushes_no_history() {
        let mut draft = draft();
        draft.edit(|working| working.params = "freq=1k va=3m".to_owned());
        assert!(!draft.can_undo());
        assert!(!draft.is_dirty());
    }

    #[test]
    fn revert_is_one_undoable_step() {
        let mut draft = draft();
        draft.edit(|working| working.params = "va=6m freq=1k".to_owned());
        draft.revert();

        assert!(!draft.is_dirty());
        assert!(draft.undo());
        assert_eq!(draft.working().params, "va=6m freq=1k");
    }

    #[test]
    fn applying_keeps_the_id_and_clears_the_history() {
        let mut draft = draft();
        let id = draft.saved().id();
        draft.edit(|working| working.params = "va=6m freq=1k".to_owned());
        let applied = draft.to_apply(|| 99);
        assert_eq!(applied.id(), id);
        assert_eq!(applied.modified_unix_ms(), 99);
        draft.applied(applied);

        assert!(!draft.is_dirty());
        assert!(!draft.can_undo());
        assert_eq!(draft.saved().params, "va=6m freq=1k");
    }
}
