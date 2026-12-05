//! The project's rule deck as steps of the one Undo.
//!
//! The rule deck is project state, applied from Design rule setup. Every apply
//! is one step holding the deck as it was and as it became. A step stands on
//! what its last move left: a change made since to the deck refuses it and
//! says so, rather than overwriting that change.

use super::*;
use rspice_design::drc::DesignRuleDeck;

/// One committed change to the project's rule deck.
#[derive(Debug, Clone)]
pub struct DesignPolicyEditRecord {
    description: String,
    before: DesignRuleDeck,
    after: DesignRuleDeck,
}

impl Model {
    /// Make `candidate` the project's rule deck, as one step of Undo
    /// described by `description`. Refused when it changes nothing, or when
    /// the project is read-only.
    pub fn publish_design_rules(
        &mut self,
        candidate: DesignRuleDeck,
        description: impl Into<String>,
    ) -> Result<(), String> {
        if self.safe_mode.project_read_only() {
            return Err("The project is open read-only.".to_owned());
        }
        let before = (*self.workspace.content.design_rules).clone();
        if candidate == before {
            return Err("Nothing to apply: the rule deck is unchanged.".to_owned());
        }
        replace(self, &candidate);
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::DesignPolicyEdit(Box::new(DesignPolicyEditRecord {
                description: description.into(),
                before,
                after: candidate,
            })),
        );
        Ok(())
    }
}

impl DesignPolicyEditRecord {
    pub(super) fn description(&self) -> &str {
        &self.description
    }

    pub(super) fn after_design_matches(&self, state: &Model) -> bool {
        *state.workspace.content.design_rules == self.after
    }

    pub(super) fn before_design_matches(&self, state: &Model) -> bool {
        *state.workspace.content.design_rules == self.before
    }

    pub(super) fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "The rule deck cannot be {operation} without an open project."
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "The rule deck cannot be {operation} while the project is read-only."
            ));
        }
        Ok(())
    }

    pub(super) fn apply_before(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.after_design_matches(state) {
            return Err(
                "The rule deck change cannot be undone because the deck changed since.".to_owned(),
            );
        }
        self.validate_mutation(state, "undone")?;
        replace(state, &self.before);
        Ok(())
    }

    pub(super) fn apply_after(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.before_design_matches(state) {
            return Err(
                "The rule deck change cannot be redone because the deck changed since.".to_owned(),
            );
        }
        self.validate_mutation(state, "redone")?;
        replace(state, &self.after);
        Ok(())
    }
}

/// Write `deck` as the project's rule deck, and check the drawing in front
/// again under it, so its findings show at the severities just set.
fn replace(state: &mut Model, deck: &DesignRuleDeck) {
    *state.workspace.content.design_rules = deck.clone();
    state.workspace.content.project_metadata_dirty = true;
    state.recheck_drawing_in_front();
}
