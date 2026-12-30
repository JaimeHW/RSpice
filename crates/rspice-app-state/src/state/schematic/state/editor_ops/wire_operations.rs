//! Reshaping existing wires.
//!
//! Splitting wires, moving shared vertices, and maintaining conductor topology.

use super::super::*;
use rspice_design::schematic::kept_nets::{NetChange, OpenPins};
use rspice_design::schematic::moved_pins::MovedPins;
use rspice_design::schematic::owned::BeforeMove;
use rspice_design::schematic::wire_edit::PartedWire;

impl SchematicState {
    // =========================================================================
    // Wire Operations (Commercial-Grade)
    // =========================================================================

    /// Split a wire into two wires at the given point
    ///
    /// If the point is exactly on the wire (either at a vertex or on a segment),
    /// this will create two new wires: one from the original start to the split point,
    /// and one from the split point to the original end.
    ///
    /// Returns `Some((wire_before_id, wire_after_id))` if successful, `None` otherwise.
    ///
    /// # Arguments
    /// * `wire_id` - The ID of the wire to split
    /// * `at_point` - The point at which to split (must be on the wire)
    pub fn split_wire(&mut self, wire_id: u64, at_point: Point) -> Option<(u64, u64)> {
        let split = self.design.split_wire(wire_id, at_point);
        if let Some((before, after)) = split {
            self.follow_parted_wires(&[PartedWire {
                id: wire_id,
                pieces: vec![before, after],
            }]);
        }
        split
    }

    /// Take over what an edit did to the wires `parted`: what was selected
    /// stays selected, so the pieces of a selected wire are selected in its
    /// place. Says whether there were any.
    pub(super) fn follow_parted_wires(&mut self, parted: &[PartedWire]) -> bool {
        let selected = &mut self.session.editor.selection.wires;
        for wire in parted {
            if selected.remove(&wire.id) {
                selected.extend(&wire.pieces);
            }
        }
        self.session.is_dirty |= !parted.is_empty();
        !parted.is_empty()
    }

    /// Split the wires that pins of `components` land inside, so each pin
    /// owns a vertex there and the wire follows the part. A pin on an
    /// unmarked crossing of two wires is left for the user to resolve, and a
    /// part with two pins on one run of a wire stands in series on it, unless
    /// the wire is one of `laid_with`, which came with the parts.
    pub fn split_wires_under_pins(
        &mut self,
        components: &std::collections::HashSet<u64>,
        laid_with: &std::collections::HashSet<u64>,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
        _scope: &ActiveSheetTopology,
    ) -> bool {
        let parts = self
            .design
            .document()
            .components
            .iter()
            .filter(|component| components.contains(&component.id))
            .map(&mut terminal_points_for)
            .collect::<Vec<_>>();
        let parted = self.design.split_wires_under_pins(&parts, laid_with);
        self.follow_parted_wires(&parted)
    }

    /// What is connected to what before the selection moves, for
    /// [`Self::settle_moved_parts`]. A label or tap selected by itself joins
    /// what it is put on.
    pub fn before_move(
        &self,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> BeforeMove {
        self.design
            .before_move(self.placed_by_the_selection(), terminal_points_for)
    }

    /// [`Self::before_move`] for the drawing as the pending operation found
    /// it; `None` when none is pending.
    pub fn before_pending_move(
        &self,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> Option<BeforeMove> {
        self.design
            .before_pending_move(self.placed_by_the_selection(), terminal_points_for)
    }

    fn placed_by_the_selection(&self) -> std::collections::HashSet<u64> {
        let selection = &self.session.editor.selection;
        selection
            .net_labels
            .iter()
            .chain(&selection.bus_taps)
            .copied()
            .collect()
    }

    /// [`Self::settle_moved_parts`] for `parts` that moved without turning.
    pub fn settle_moved_selection(
        &mut self,
        before: &BeforeMove,
        parts: &std::collections::HashSet<u64>,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
        scope: &ActiveSheetTopology,
    ) -> Result<(), NetChange> {
        let moved = self
            .design
            .pins_moved_since(before, parts, &mut terminal_points_for);
        self.settle_moved_parts(before, &moved, terminal_points_for, scope)
    }

    /// Finish an edit that moved, turned or redrew the parts of `moved`: a
    /// pin taken off a pin it touched gets a wire back to it, a pin that
    /// landed inside a wire splits it, and the junction policy tidies the
    /// result.
    ///
    /// Refused, with the first two places it is about, when the edit joined
    /// two nets or parted one. The caller then takes the edit back.
    pub fn settle_moved_parts(
        &mut self,
        before: &BeforeMove,
        moved: &MovedPins,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
        scope: &ActiveSheetTopology,
    ) -> Result<(), NetChange> {
        if self.session.read_only {
            return Ok(());
        }
        if let Some(change) = self.bridge_and_compare(before, moved, &mut terminal_points_for) {
            return Err(change);
        }
        self.tidy_moved_parts(before, moved, terminal_points_for, scope);
        Ok(())
    }

    /// Give each pin of `moved` taken off a pin it touched a wire back to it,
    /// and return the first two nets the edit joined or parted.
    ///
    /// A loose part set down inside a wire stands in series on it, which
    /// parts that wire as the user means to: the nets are compared before
    /// the pins split what they landed on.
    pub(super) fn bridge_and_compare(
        &mut self,
        before: &BeforeMove,
        moved: &MovedPins,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> Option<NetChange> {
        if self
            .design
            .bridge_broken_abutments(before, moved, &mut terminal_points_for)
        {
            self.session.is_dirty = true;
        }
        if moved.is_empty() {
            return None;
        }
        self.design
            .net_change_since(before, moved, OpenPins::Join, terminal_points_for)
    }

    /// Split the wires the pins of `moved` landed inside, and tidy the
    /// result as the junction policy says.
    pub(super) fn tidy_moved_parts(
        &mut self,
        before: &BeforeMove,
        moved: &MovedPins,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
        scope: &ActiveSheetTopology,
    ) {
        let laid_with = self.design.wires_laid_with(before, moved);
        self.split_wires_under_pins(
            &moved.parts().collect(),
            &laid_with,
            terminal_points_for,
            scope,
        );
        let automatic_junctions = self.session.editor.automatic_junctions;
        self.cleanup_wire_topology_with_junction_policy(automatic_junctions, scope);
    }

    /// Optimize all wires by removing collinear intermediate points
    pub fn optimize_all_wires(&mut self, _scope: &ActiveSheetTopology) {
        if self.design.optimize_all_wires() {
            self.session.is_dirty = true;
        }
    }

    /// Remove degenerate segments from all wires
    ///
    /// This is a cleanup operation that removes:
    /// 1. Zero-length segments (consecutive identical points)
    /// 2. Wires that become invalid after cleanup (< 2 points)
    ///
    /// This is called automatically after wire editing operations to ensure
    /// the schematic maintains valid topology. Matches Cadence Virtuoso behavior.
    ///
    /// # Returns
    /// A tuple of (wires_modified, wires_removed) counts
    pub fn remove_degenerate_segments(&mut self, _scope: &ActiveSheetTopology) -> (usize, usize) {
        let (wires_modified, wires_removed) = self.design.remove_degenerate_segments();
        if wires_modified > 0 || wires_removed > 0 {
            self.session.is_dirty = true;
        }
        (wires_modified, wires_removed)
    }

    /// Clean up wire topology after bulk editing: remove degenerate segments,
    /// drop collinear points, join collinear wires, then maintain junctions
    /// under the resolved document/user junction policy. Manual-junction
    /// projects still receive safe geometric cleanup, but existing explicit
    /// junction ownership is never synthesized away.
    pub fn cleanup_wire_topology_with_junction_policy(
        &mut self,
        automatic_junctions: bool,
        scope: &ActiveSheetTopology,
    ) {
        self.remove_degenerate_segments(scope);
        self.optimize_all_wires(scope);
        self.join_collinear_wires(scope);
        if automatic_junctions {
            self.update_wire_junctions(scope);
        } else {
            self.remove_orphan_junctions(scope);
        }
    }

    /// Move ALL wire vertices at a given position to a new position
    ///
    /// This is the professional EDA behavior for junction/corner dragging:
    /// when you drag a point where multiple wires meet, all of them move together.
    ///
    /// For T-junctions where a wire passes through without a vertex, we first
    /// split that wire at the junction point so it can move with the others.
    ///
    /// # Arguments
    /// * `old_pos` - The current position of the vertices to move
    /// * `new_pos` - The new position
    ///
    /// Returns true if any vertices were moved
    pub fn move_all_vertices_at(
        &mut self,
        old_pos: Point,
        new_pos: Point,
        scope: &ActiveSheetTopology,
    ) -> bool {
        if old_pos == new_pos {
            return false;
        }

        // First, check if this is a junction point where wires might pass through
        // without having a vertex. If so, split those wires first.
        let is_junction = self
            .design
            .document()
            .junctions
            .iter()
            .any(|j| j.pos == old_pos);
        if is_junction {
            // Split any wires that pass through this junction point but don't have a vertex there
            self.split_wires_at_t_junction(old_pos, scope);
        }

        let moved = self.design.move_vertices_at(old_pos, new_pos);
        if moved {
            self.session.is_dirty = true;
        }
        moved
    }
}
