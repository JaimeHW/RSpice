//! Geometry mutations update the live owner's topology revision.
use super::super::component::Component;
use super::super::document::SchematicDocument;
use super::super::history::SchematicSnapshot;
use super::super::kept_nets::{KeptNets, NetChange, OpenPins};
use super::super::moved_pins::MovedPins;
use super::super::movement::{
    self, DragBaseline, DragBaselineRecords, DragRubberBand, MoveSelectionError, MoveSelectionMode,
    MovementImpact, MovementSelection,
};
use super::super::stretch::{self, StretchOrthogonalPolicy, StretchSelectionError, StretchTarget};
use super::super::wire::Wire;
use super::Schematic;
use rspice_design_model::Point;
use std::collections::{BTreeSet, HashMap, HashSet};

/// A drawing before some of it moves, and what is connected to what in it.
#[derive(Debug, Clone)]
pub struct BeforeMove {
    pub(super) records: DragBaselineRecords,
    pub(super) nets: KeptNets,
    placed: HashSet<u64>,
}

impl BeforeMove {
    /// The parts with a pin on either net `change` is about.
    pub fn parts_on(&self, change: NetChange) -> BTreeSet<u64> {
        self.nets.parts_on(change)
    }
}

impl Schematic {
    /// See [`movement::move_components_with_wires_resolved`].
    pub fn move_components_with_wires_resolved(
        &mut self,
        selection: MovementSelection<'_>,
        moves: &[(u64, Point)],
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> MovementImpact {
        let impact = movement::move_components_with_wires_resolved(
            &mut self.document,
            selection,
            moves,
            terminal_points_for,
        );
        if impact.topology_changed {
            self.invalidate_topology();
        }
        impact
    }
    /// One frame of a mouse drag, laid from the document as the pending
    /// gesture found it.
    pub fn drag_selection_with_rubber_band_resolved(
        &mut self,
        selection: MovementSelection<'_>,
        delta: Point,
        rubber_band: DragRubberBand,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> MovementImpact {
        let baseline = self
            .history
            .pending_baseline()
            .map(|snapshot| DragBaseline {
                components: &snapshot.components,
                wires: &snapshot.wires,
                connections: &snapshot.connections,
                buses: &snapshot.buses,
                bus_taps: &snapshot.bus_taps,
                junctions: &snapshot.junctions,
                net_labels: &snapshot.net_labels,
                probes: &snapshot.probes,
            });
        let impact = movement::drag_selection_with_rubber_band_resolved(
            &mut self.document,
            baseline,
            selection,
            delta,
            rubber_band,
            terminal_points_for,
        );
        if impact.topology_changed {
            self.invalidate_topology();
        }
        impact
    }
    pub fn move_selection_with_mode_resolved(
        &mut self,
        selection: MovementSelection<'_>,
        delta: Point,
        mode: MoveSelectionMode,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> Result<MovementImpact, MoveSelectionError> {
        let impact = movement::move_selection_with_mode_resolved(
            &mut self.document,
            selection,
            delta,
            mode,
            terminal_points_for,
        )?;
        if impact.topology_changed {
            self.invalidate_topology();
        }
        Ok(impact)
    }
    /// The drawing now, for [`Self::net_change_since`] to compare with once
    /// parts have moved. `placed` are the labels and taps the edit places by
    /// themselves.
    pub fn before_move(
        &self,
        placed: HashSet<u64>,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> BeforeMove {
        BeforeMove {
            records: DragBaselineRecords::of(&self.document),
            nets: KeptNets::of(&self.document, &placed, terminal_points_for),
            placed,
        }
    }
    /// [`Self::before_move`] for the drawing as the pending operation found
    /// it, of which only what the drawing still holds counts: a caller with
    /// another sheet out of reach compares its own.
    pub fn before_pending_move(
        &self,
        placed: HashSet<u64>,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> Option<BeforeMove> {
        let before = self.history.pending_baseline()?;
        Some(self.before_move_from(before, placed, terminal_points_for))
    }
    /// [`Self::before_move`] for the drawing as `before` has it, of which
    /// only what the drawing still holds counts.
    pub fn before_move_from(
        &self,
        before: &SchematicSnapshot,
        placed: HashSet<u64>,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> BeforeMove {
        fn held<T: Clone>(before: &[T], now: &[T], id: impl Fn(&T) -> u64) -> Vec<T> {
            let now = now.iter().map(&id).collect::<HashSet<_>>();
            let held = before.iter().filter(|item| now.contains(&id(item)));
            held.cloned().collect()
        }
        let now = &self.document;
        let document = SchematicDocument {
            components: held(&before.components, &now.components, |item| item.id),
            wires: held(&before.wires, &now.wires, |item| item.id),
            buses: held(&before.buses, &now.buses, |item| item.id),
            bus_taps: held(&before.bus_taps, &now.bus_taps, |item| item.id),
            junctions: held(&before.junctions, &now.junctions, |item| item.id),
            net_labels: held(&before.net_labels, &now.net_labels, |item| item.id),
            ..SchematicDocument::default()
        };
        BeforeMove {
            records: DragBaselineRecords::of(&document),
            nets: KeptNets::of(&document, &placed, terminal_points_for),
            placed,
        }
    }
    /// Where the pins of `parts` went since `before`, each part having the
    /// pins it had.
    pub fn pins_moved_since(
        &self,
        before: &BeforeMove,
        parts: &HashSet<u64>,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> MovedPins {
        let mut moved = MovedPins::default();
        let now = self.document.components.iter();
        let now = now
            .filter(|part| parts.contains(&part.id))
            .map(|part| (part.id, part))
            .collect::<HashMap<_, _>>();
        for stood in before.records.baseline().components {
            if let Some(part) = now.get(&stood.id) {
                moved.insert_same_pins(
                    stood.id,
                    terminal_points_for(stood),
                    terminal_points_for(part),
                );
            }
        }
        moved
    }
    /// The wires that are the parts of `moved`'s own: each one that ended on
    /// or ran through a pin of theirs `before`, and each one the edit laid.
    pub fn wires_laid_with(&self, before: &BeforeMove, moved: &MovedPins) -> HashSet<u64> {
        let stood = moved
            .iter()
            .filter_map(|(_, pin)| pin.before)
            .collect::<HashSet<_>>();
        let met = |wire: &Wire| {
            wire.points.iter().any(|point| stood.contains(point))
                || stood.iter().any(|pin| wire.contains_point(*pin))
        };
        let others = before.records.baseline().wires.iter();
        let others = others
            .filter(|wire| !met(wire))
            .map(|wire| wire.id)
            .collect::<HashSet<_>>();
        let wires = self.document.wires.iter().map(|wire| wire.id);
        wires.filter(|id| !others.contains(id)).collect()
    }
    /// Carry what is connected to the pins of parts redrawn where they stand
    /// to where `moved` says the pins went, laid as a part move lays it.
    pub fn follow_redrawn_parts(
        &mut self,
        before: &BeforeMove,
        moved: &MovedPins,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) {
        let parts = moved.parts().collect::<HashSet<_>>();
        let none = HashSet::new();
        movement::follow_moved_pins(
            &mut self.document,
            before.records.baseline(),
            MovementSelection {
                components: &parts,
                wires: &none,
                buses: &none,
                bus_taps: &none,
                net_labels: &none,
                design_notes: &none,
                documentation_shapes: &none,
                probes: &none,
            },
            moved,
            DragRubberBand::Orthogonal,
            Point::origin(),
            &mut terminal_points_for,
        );
        self.invalidate_topology();
    }
    /// Put the wires, dots, labels, probes and taps back as they were
    /// `before`; the parts, and the names of the pins wires end on, stay as
    /// they are now.
    pub fn put_wiring_back(&mut self, before: &BeforeMove) {
        let records = before.records.baseline();
        self.document.wires = records.wires.to_vec();
        self.document.junctions = records.junctions.to_vec();
        self.document.net_labels = records.net_labels.to_vec();
        self.document.probes = records.probes.to_vec();
        self.document.bus_taps = records.bus_taps.to_vec();
        self.invalidate_topology();
    }
    /// The first two nets joined or parted since `before`.
    pub fn net_change_since(
        &self,
        before: &BeforeMove,
        moved: &MovedPins,
        open: OpenPins,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> Option<NetChange> {
        let now = KeptNets::of(&self.document, &before.placed, terminal_points_for);
        before.nets.change(&now, moved, open)
    }
    /// See [`movement::bridge_broken_abutments`].
    pub fn bridge_broken_abutments(
        &mut self,
        before: &BeforeMove,
        moved: &MovedPins,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> bool {
        let laid = movement::bridge_broken_abutments(
            &mut self.document,
            &mut self.identity,
            before.records.baseline(),
            moved,
            terminal_points_for,
        );
        if laid {
            self.invalidate_topology();
        }
        laid
    }
    pub fn move_wire(&mut self, wire_id: u64, delta: Point) -> MovementImpact {
        let impact = movement::move_wire(&mut self.document, wire_id, delta);
        if impact.topology_changed {
            self.invalidate_topology();
        }
        impact
    }
    pub fn move_selection_resolved(
        &mut self,
        selection: MovementSelection<'_>,
        delta: Point,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> MovementImpact {
        let impact = movement::move_selection_resolved(
            &mut self.document,
            selection,
            delta,
            terminal_points_for,
        );
        if impact.topology_changed {
            self.invalidate_topology();
        }
        impact
    }
    pub fn move_junction(&mut self, old_pos: Point, new_pos: Point) -> MovementImpact {
        let impact = movement::move_junction(&mut self.document, old_pos, new_pos);
        if impact.topology_changed {
            self.invalidate_topology();
        }
        impact
    }
    pub fn stretch_target_resolved(
        &mut self,
        delta: Point,
        target: StretchTarget,
        policy: StretchOrthogonalPolicy,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
        component_bounds_for: impl FnMut(&Component) -> (i32, i32, i32, i32),
    ) -> Result<bool, StretchSelectionError> {
        let changed = stretch::stretch_target_resolved(
            &mut self.document,
            delta,
            target,
            policy,
            terminal_points_for,
            component_bounds_for,
        )?;
        if changed
            && matches!(
                target,
                StretchTarget::WireSegment { .. } | StretchTarget::BusSegment { .. }
            )
        {
            self.invalidate_topology();
        }
        Ok(changed)
    }
}
