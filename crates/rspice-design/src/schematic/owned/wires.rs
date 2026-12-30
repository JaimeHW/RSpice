//! Wire mutations and attachment rebuilding owned by the live document.
use super::super::wire_edit::{self, PartedWire};
use super::Schematic;
use rspice_design_model::Point;

impl Schematic {
    pub fn add_wire(&mut self, points: Vec<Point>) -> Option<u64> {
        let id = wire_edit::add_wire(&mut self.document, &mut self.identity, points);
        if id.is_some() {
            self.invalidate_topology();
        }
        id
    }
    pub fn split_wire(&mut self, wire_id: u64, at_point: Point) -> Option<(u64, u64)> {
        let split =
            wire_edit::split_wire(&mut self.document, &mut self.identity, wire_id, at_point);
        if split.is_some() {
            self.invalidate_topology();
        }
        split
    }
    /// `parts` holds each part's pins and `laid_with` the wires that are the
    /// parts' own; see [`wire_edit::split_wires_under_pins`].
    pub fn split_wires_under_pins(
        &mut self,
        parts: &[Vec<Point>],
        laid_with: &std::collections::HashSet<u64>,
    ) -> Vec<PartedWire> {
        let parted = wire_edit::split_wires_under_pins(
            &mut self.document,
            &mut self.identity,
            parts,
            laid_with,
        );
        if !parted.is_empty() {
            self.invalidate_topology();
        }
        parted
    }
    /// See [`wire_edit::split_wires_at`].
    pub fn split_wires_at(&mut self, points: &[Point]) -> Vec<PartedWire> {
        let parted = wire_edit::split_wires_at(&mut self.document, &mut self.identity, points);
        if !parted.is_empty() {
            self.invalidate_topology();
        }
        parted
    }
    /// See [`wire_edit::merge_collinear_wires`].
    pub fn merge_collinear_wires(
        &mut self,
        seeds: Option<&std::collections::HashSet<u64>>,
        join_end_to_end: bool,
    ) -> bool {
        let changed = wire_edit::merge_collinear_wires(
            &mut self.document,
            &mut self.identity,
            seeds,
            join_end_to_end,
        );
        if changed {
            self.invalidate_topology();
        }
        changed
    }
    pub fn optimize_all_wires(&mut self) -> bool {
        let mut changed = wire_edit::optimize_all_wires(&mut self.document);
        changed |= wire_edit::split_fold_backs(&mut self.document, &mut self.identity);
        if changed {
            self.invalidate_topology();
        }
        changed
    }
    pub fn remove_degenerate_segments(&mut self) -> (usize, usize) {
        let counts = wire_edit::remove_degenerate_segments(&mut self.document);
        if counts.0 > 0 || counts.1 > 0 {
            self.invalidate_topology();
        }
        counts
    }
    pub fn move_vertices_at(&mut self, old_pos: Point, new_pos: Point) -> bool {
        let moved = wire_edit::move_vertices_at(&mut self.document, old_pos, new_pos);
        if moved {
            self.invalidate_topology();
        }
        moved
    }
}
