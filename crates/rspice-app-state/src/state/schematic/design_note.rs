//! Design-note placement authority and undo-bound editing.

use super::{Point, SchematicState};
pub use rspice_design::schematic::design_note::{
    DesignNote, DesignNoteError, DesignNoteKind, DesignNoteLayer, RequirementTarget,
};
use rspice_design::schematic::design_note::{normalize_design_note_text, validate_kind_text};

pub use rspice_schematic_editor::session::design_note::PendingDesignNotePlacement;

impl SchematicState {
    pub fn validate_pending_design_note(
        &self,
        pending: &PendingDesignNotePlacement,
    ) -> Result<(), DesignNoteError> {
        if self.session.read_only {
            return Err(DesignNoteError::ReadOnly);
        }
        if pending.topology_version != self.topology_version() {
            return Err(DesignNoteError::StaleDocument);
        }
        if pending.expected_design_notes != self.design.document().design_notes {
            return Err(DesignNoteError::StaleDocument);
        }
        if pending.layer != DesignNoteLayer::DrawingAnnotation {
            return Err(DesignNoteError::InvalidLayer);
        }
        let normalized = normalize_design_note_text(&pending.text)?;
        if normalized != pending.text {
            return Err(DesignNoteError::NonCanonicalText);
        }
        validate_kind_text(pending.kind, &pending.text)
    }

    /// Commit one design note as one undo transaction. The object is
    /// intentionally excluded from electrical connectivity collections.
    pub fn place_pending_design_note(
        &mut self,
        pos: Point,
        pending: PendingDesignNotePlacement,
    ) -> Result<u64, DesignNoteError> {
        self.validate_pending_design_note(&pending)?;
        let edit = self.design.place_design_note(
            pos,
            pending.kind,
            pending.text,
            (pending.text_size_percent, pending.align),
        )?;
        self.session.editor.selection.clear();
        self.finish_document_edit(edit.committed);
        if edit.committed {
            Ok(edit.value)
        } else {
            Err(DesignNoteError::ReadOnly)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_is_non_electrical_and_one_undo_record() {
        let mut schematic = SchematicState::default();
        let pending = PendingDesignNotePlacement::new(
            DesignNoteKind::PlainText,
            "Bias network",
            schematic.topology_version(),
            &schematic.design.document().design_notes,
        )
        .unwrap();
        let topology = schematic.topology_version();
        let id = schematic
            .place_pending_design_note(Point::new(4, 7), pending)
            .unwrap();
        assert_eq!(schematic.design.document().design_notes.len(), 1);
        assert_eq!(schematic.design.document().design_notes[0].id, id);
        assert!(schematic.design.document().components.is_empty());
        assert!(schematic.design.document().wires.is_empty());
        assert_eq!(schematic.topology_version(), topology);
        assert!(schematic.can_undo());
        assert!(schematic.undo());
        assert!(schematic.design.document().design_notes.is_empty());
    }

    #[test]
    fn armed_note_contract_rejects_non_electrical_document_drift() {
        let mut schematic = SchematicState::default();
        let pending = PendingDesignNotePlacement::new(
            DesignNoteKind::PlainText,
            "Bias network",
            schematic.topology_version(),
            &schematic.design.document().design_notes,
        )
        .unwrap();
        schematic.design.document_mut_for_test().design_notes.push(
            DesignNote::new(
                99,
                Point::new(1, 1),
                DesignNoteKind::PlainText,
                "Concurrent note",
            )
            .unwrap(),
        );

        assert_eq!(
            schematic.validate_pending_design_note(&pending),
            Err(DesignNoteError::StaleDocument)
        );
    }
}
