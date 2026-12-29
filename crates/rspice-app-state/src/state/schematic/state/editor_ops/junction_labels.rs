//! Junctions and net labels.
//!
//! The two annotations that change what a drawing means: a junction makes
//! crossing wires connect, and a net label names the net it sits on. Adding
//! or removing either invalidates cached connectivity.

use super::super::*;

impl SchematicState {
    // =========================================================================
    // Junction Management
    // =========================================================================

    /// Add an explicit junction at a position
    pub fn add_junction(&mut self, pos: Point) -> u64 {
        let (id, inserted) = self.design.add_junction(pos);
        if inserted {
            self.session.is_dirty = true;
        }
        id
    }

    /// Remove a junction by ID
    pub fn remove_junction(&mut self, id: u64) -> bool {
        let removed = self.design.remove_junction(id);
        if removed {
            self.session.is_dirty = true;
        }
        removed
    }

    /// Mark one pin of a placed part as meant to stay open, or clear the
    /// mark. Says whether that changed anything.
    pub fn set_pin_no_connect(&mut self, component_id: u64, pin: &str, flagged: bool) -> bool {
        let changed = self.design.set_pin_no_connect(component_id, pin, flagged);
        if changed {
            self.session.is_dirty = true;
        }
        changed
    }

    /// Make every label that carries `name` beside a supply of that name the
    /// supply's own symbol, as one undo step. Returns how many: none on a
    /// read-only view.
    pub fn connect_labels_to_supply(&mut self, name: &str, sheets: &SheetMembership) -> usize {
        let mut connected = 0;
        self.with_undo("connect label to supply", |schematic| {
            connected = (schematic.design).connect_labels_to_supply(name, |id| sheets.sheet(id));
            schematic.session.is_dirty |= connected > 0;
        });
        connected
    }

    /// Leave the parts `ids` names out of simulation, or put them back, as
    /// one undo step. Returns how many changed: none on a read-only view.
    pub fn set_excluded_from_simulation(&mut self, ids: &[u64], excluded: bool) -> usize {
        let description = if excluded {
            "exclude from simulation"
        } else {
            "include in simulation"
        };
        let mut changed = 0;
        self.with_undo(description, |schematic| {
            changed = schematic.design.set_excluded_from_simulation(ids, excluded);
            if changed > 0 {
                schematic.session.is_dirty = true;
            }
        });
        changed
    }

    /// Check if a junction exists at a position
    pub fn has_junction(&self, pos: Point) -> bool {
        self.design
            .document()
            .junctions
            .iter()
            .any(|j| j.pos == pos)
    }

    /// Add a net label at the given position
    #[cfg(any(test, feature = "test-support"))]
    pub fn add_net_label(&mut self, pos: Point, name: String) -> u64 {
        let id = self.design.add_net_label(pos, name);
        self.session.is_dirty = true;
        id
    }
    pub fn add_net_label_with_kind(
        &mut self,
        pos: Point,
        name: String,
        kind: crate::state::NetLabelKind,
    ) -> u64 {
        let id = self.design.add_net_label_with_kind(pos, name, kind);
        self.session.is_dirty = true;
        id
    }

    /// Stand the name of each of `labels`, just put down, away from the pin
    /// or wire end it stands on and clear of what is drawn there. `hidden`
    /// names the cell view's other sheets' objects, and `symbol` gives the
    /// authored symbol a library cell instance is drawn with. Says whether
    /// any name moved.
    pub fn turn_net_labels_to_attachment<'s>(
        &mut self,
        labels: &[u64],
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s rspice_design::resolved_symbol::ResolvedCellSymbol>,
    ) -> bool {
        let turned = self
            .design
            .turn_net_labels_to_attachment(labels, hidden, symbol);
        if turned {
            self.session.is_dirty = true;
        }
        turned
    }

    /// Reset selected net names and part fields together.
    pub fn reset_label_positions<'s>(
        &mut self,
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s rspice_design::resolved_symbol::ResolvedCellSymbol>,
    ) -> bool {
        if self.session.read_only {
            return false;
        }
        self.begin_operation("reset label position");
        self.design
            .reset_label_positions(&self.session.editor.selection, hidden, symbol);
        self.end_operation()
    }

    /// Arrange colliding names as one undoable edit, with no history entry
    /// or dirty flag if all names already stand clear.
    pub fn arrange_net_labels<'s>(
        &mut self,
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s rspice_design::resolved_symbol::ResolvedCellSymbol>,
    ) -> usize {
        use rspice_design::schematic::label_side::{LabelGround, arranged_label_sides};
        let turns = arranged_label_sides(LabelGround::of(self.document(), &hidden), symbol);
        if turns.is_empty() {
            return 0;
        }
        self.begin_operation("arrange net labels");
        if self.design.apply_arranged_labels(&turns) {
            self.session.is_dirty = true;
        }
        self.end_operation();
        turns.len()
    }

    /// Inside an open operation: turn each net label the operation carried
    /// onto a pin or wire end, or whose pin or wire end it turned, to read
    /// away from what it stands on now, and each whose name it drew something
    /// on to a clear side. Any other label keeps its side. `hidden` names the
    /// cell view's other sheets' objects. Says whether any name moved.
    pub fn follow_net_labels_to_attachment<'s>(
        &mut self,
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s rspice_design::resolved_symbol::ResolvedCellSymbol>,
    ) -> bool {
        let turned = self.design.follow_net_labels_to_attachment(hidden, symbol);
        if turned {
            self.session.is_dirty = true;
        }
        turned
    }

    /// On a preview's copy of the live drawing, `before`: turn the labels
    /// the previewed edit turns, as it will when it lands. Says whether any
    /// name moved.
    pub fn follow_net_labels_from<'s>(
        &mut self,
        before: &rspice_design::schematic::document::SchematicDocument,
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s rspice_design::resolved_symbol::ResolvedCellSymbol>,
    ) -> bool {
        self.design.follow_net_labels_from(before, hidden, symbol)
    }

    /// Stand each label a paste laid down as the copy it came from read,
    /// unless its pin or wire end reads another way where it landed, or its
    /// name would stand on something there.
    /// `copied` is the copy as it was taken, before R or M turned it while
    /// it floated, and `pasted` pairs each copied label's id with the id of
    /// the label laid down for it. `hidden` names the cell view's other
    /// sheets' objects. Says whether any name moved.
    pub fn settle_pasted_label_sides<'s>(
        &mut self,
        copied: &rspice_design::schematic::clipboard::ClipboardData,
        pasted: &[(u64, u64)],
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s rspice_design::resolved_symbol::ResolvedCellSymbol>,
    ) -> bool {
        let turned = self
            .design
            .settle_pasted_label_sides(copied, pasted, hidden, symbol);
        if turned {
            self.session.is_dirty = true;
        }
        turned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_a_label_invalidates_connectivity_state() {
        let mut schematic = SchematicState::default();
        let topology_before = schematic.topology_version();

        let id = schematic.add_net_label(Point::new(2, 3), "sense".to_owned());

        assert!(schematic.session.is_dirty);
        assert_eq!(
            schematic.design.document().net_labels,
            vec![NetLabel::new(id, Point::new(2, 3), "sense")]
        );
        assert_ne!(schematic.topology_version(), topology_before);
    }
}
