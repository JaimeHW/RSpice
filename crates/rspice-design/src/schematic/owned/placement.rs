//! Typed placement and orientation changes on the live schematic owner.
use super::super::{
    clipboard::ClipboardData,
    component::{Component, LibraryCellInstance},
    component_edit::{self, ComponentModelOverride, ComponentPlacement, SelectionTurn},
    component_type::ComponentType,
    document::SchematicDocument,
    history::SchematicSnapshot,
    junction_edit,
    label_side::{self, LabelGround, follow_label_sides, placed_label_sides},
    moved_pins::MovedPins,
    net_label::{NetLabelKind, NetLabelSide},
    selection::Selection,
};
use super::Schematic;
use crate::resolved_symbol::ResolvedCellSymbol;
use rspice_design_model::Point;
use std::collections::HashMap;

impl Schematic {
    pub fn add_component(
        &mut self,
        kind: ComponentType,
        placement: ComponentPlacement,
        model: Option<ComponentModelOverride<'_>>,
    ) -> u64 {
        let id = component_edit::add_component(
            &mut self.document,
            &mut self.identity,
            kind,
            placement,
            model,
        );
        self.invalidate_topology();
        id
    }
    pub fn add_library_cell_component(
        &mut self,
        placement: ComponentPlacement,
        binding: LibraryCellInstance,
    ) -> u64 {
        let id = component_edit::add_library_cell_component(
            &mut self.document,
            &mut self.identity,
            placement,
            binding,
        );
        self.invalidate_topology();
        id
    }
    /// See [`component_edit::transform_selection`].
    pub fn transform_selection(
        &mut self,
        selection: &Selection,
        turn: SelectionTurn<'_>,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> Option<MovedPins> {
        let moved = component_edit::transform_selection(
            &mut self.document,
            selection,
            turn,
            terminal_points_for,
        )?;
        self.invalidate_topology();
        Some(moved)
    }
    /// Mark one pin of a placed part as meant to stay open, or clear the
    /// mark. Says whether that changed anything.
    pub fn set_pin_no_connect(&mut self, component_id: u64, pin: &str, flagged: bool) -> bool {
        // Found and checked before the document is written, so a request
        // that changes nothing leaves the drawing's stamp alone.
        let Some(index) = self.document.components.iter().position(|component| {
            component.id == component_id && component.is_no_connect(pin) != flagged
        }) else {
            return false;
        };
        self.document.components[index].set_no_connect(pin, flagged);
        self.invalidate_topology();
        true
    }
    /// Leave the parts `ids` names out of simulation, or put them back.
    /// Returns how many changed.
    pub fn set_excluded_from_simulation(&mut self, ids: &[u64], excluded: bool) -> usize {
        // Found and checked before the document is written, so a request
        // that changes nothing leaves the drawing's stamp alone.
        let wanted = ids.iter().collect::<std::collections::HashSet<_>>();
        let changing = self
            .document
            .components
            .iter()
            .enumerate()
            .filter(|(_, component)| {
                wanted.contains(&component.id)
                    && component.is_excluded_from_simulation() != excluded
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if changing.is_empty() {
            return 0;
        }
        for &index in &changing {
            self.document.components[index].set_excluded_from_simulation(excluded);
        }
        self.invalidate_topology();
        changing.len()
    }
    pub fn add_junction(&mut self, pos: Point) -> (u64, bool) {
        let (id, inserted) =
            junction_edit::add_junction(&mut self.document, &mut self.identity, pos);
        if inserted {
            self.invalidate_topology();
        }
        (id, inserted)
    }
    pub fn remove_junction(&mut self, id: u64) -> bool {
        let removed = junction_edit::remove_junction(&mut self.document, id);
        if removed {
            self.invalidate_topology();
        }
        removed
    }
    pub fn add_net_label(&mut self, pos: Point, name: String) -> u64 {
        let id = junction_edit::add_net_label(&mut self.document, &mut self.identity, pos, name);
        self.invalidate_topology();
        id
    }
    pub fn add_net_label_with_kind(&mut self, pos: Point, name: String, kind: NetLabelKind) -> u64 {
        let id = self.add_net_label(pos, name);
        if let Some(label) = self
            .document
            .net_labels
            .iter_mut()
            .find(|label| label.id == id)
        {
            label.kind = kind;
        }
        id
    }
    /// Restore automatic lettering inside one edit. Leave imported flags
    /// and rails alone, keeping each electrical anchor fixed.
    pub fn reset_label_positions<'s>(
        &mut self,
        selection: &Selection,
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) {
        use super::super::label_position::LabelPosition;
        if !selection.components.is_empty() {
            for part in &mut self.document.components {
                if selection.components.contains(&part.id) && !hidden(part.id) {
                    part.name_label_pos = LabelPosition::Auto;
                    part.value_label_pos = LabelPosition::Auto;
                    part.value_pieces.clear();
                }
            }
        }
        if selection.net_labels.is_empty() {
            return;
        }
        let mut reset = Vec::new();
        for label in &mut self.document.net_labels {
            if selection.net_labels.contains(&label.id)
                && label.kind == NetLabelKind::Local
                && label.drawing.is_native()
                && !hidden(label.id)
                && label.text_offset.take().is_some()
            {
                reset.push(label.id);
            }
        }
        if !reset.is_empty() && !self.turn_net_labels_to_attachment(&reset, hidden, symbol) {
            self.invalidate_topology();
        }
    }

    /// Stand the name of each of `labels`, just put down, away from the pin
    /// or wire end it stands on and clear of everything drawn there
    /// ([`placed_label_sides`]). A rail's name follows its symbol and is left
    /// alone. `hidden` names the
    /// cell view's other sheets' objects, which the labels do not stand on.
    /// `symbol` gives the authored symbol a library cell instance is drawn
    /// with. Says whether any name moved.
    pub fn turn_net_labels_to_attachment<'s>(
        &mut self,
        labels: &[u64],
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> bool {
        if let [id] = labels {
            if hidden(*id) {
                return false;
            }
            let Some(index) = self.document.net_labels.iter().position(|l| l.id == *id) else {
                return false;
            };
            let label = &self.document.net_labels[index];
            let (side, offset) =
                label_side::placed_label_text(&self.document, label, hidden, symbol);
            if (side, offset) == (label.side, label.text_offset) {
                return false;
            }
            self.document.net_labels[index].text_offset = offset;
            return self.set_net_label_sides(&[(index, side)]);
        }
        let ground = LabelGround::of(&self.document, &hidden);
        self.apply_arranged_labels(&placed_label_sides(ground, labels, symbol))
    }
    /// Apply the preview from [`label_side::arranged_label_sides`] without
    /// changing any electrical attachment point. The caller owns the undo step.
    pub fn apply_arranged_labels(&mut self, sides: &[(u64, NetLabelSide)]) -> bool {
        let sides: HashMap<_, _> = sides.iter().copied().collect();
        let turns = self
            .document
            .net_labels
            .iter()
            .enumerate()
            .filter_map(|(index, label)| {
                let side = *sides.get(&label.id)?;
                (side != label.side).then_some((index, side))
            })
            .collect::<Vec<_>>();
        self.set_net_label_sides(&turns)
    }

    /// Turn each net label the pending operation carried onto a pin or wire
    /// end, or whose pin or wire end it turned or reached from another side,
    /// to read away from what it stands on now, and each whose name it drew
    /// something on to a clear side ([`follow_label_sides`]), inside that
    /// operation. Any other label keeps its side, one chosen in the Inspector
    /// included. `hidden` names the cell view's other sheets' objects, and
    /// `symbol` gives the authored symbol a library cell instance is drawn
    /// with. With no operation open, nothing is turned. Says whether any
    /// name moved.
    pub fn follow_net_labels_to_attachment<'s>(
        &mut self,
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> bool {
        let Some(baseline) = self.history.pending_baseline() else {
            return false;
        };
        let before = LabelGround::of_snapshot(baseline, &hidden);
        let turned = follow_label_sides(&mut self.document, before, symbol);
        if turned {
            self.invalidate_topology();
        }
        turned
    }
    /// [`Self::follow_net_labels_to_attachment`] from `before`, of whose
    /// objects those `hidden` names have been taken out of this drawing.
    pub fn follow_net_labels_since<'s>(
        &mut self,
        before: &SchematicSnapshot,
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> bool {
        let sides = label_side::followed_label_sides(
            LabelGround::of_snapshot(before, &hidden),
            LabelGround::of(&self.document, &|_| false),
            symbol,
        );
        let turned = label_side::stand_labels(&mut self.document, sides);
        if turned {
            self.invalidate_topology();
        }
        turned
    }
    /// [`Self::follow_net_labels_to_attachment`] from `before` rather than
    /// from an open operation: a preview drawn on a copy of the live
    /// drawing, which shows its labels reading as the edit will land them.
    pub fn follow_net_labels_from<'s>(
        &mut self,
        before: &SchematicDocument,
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> bool {
        let turned =
            follow_label_sides(&mut self.document, LabelGround::of(before, &hidden), symbol);
        if turned {
            self.invalidate_topology();
        }
        turned
    }
    /// Stand each label a paste laid down as the copy it came from read,
    /// unless its pin or wire end reads another way where it landed
    /// ([`label_side::pasted_label_sides`]). `copied` is the copy as it was
    /// taken, before R or M turned it while it floated, and `pasted` pairs
    /// each copied label's id with the id of the label laid down for it.
    /// `hidden` names the cell view's other sheets' objects. Says whether
    /// any name moved.
    pub fn settle_pasted_label_sides<'s>(
        &mut self,
        copied: &ClipboardData,
        pasted: &[(u64, u64)],
        hidden: impl Fn(u64) -> bool,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> bool {
        let turned = label_side::settle_pasted_label_sides(
            &mut self.document,
            copied,
            pasted,
            &hidden,
            symbol,
        );
        if turned {
            self.invalidate_topology();
        }
        turned
    }
    /// Stand the label at each index on its side. Says whether any did.
    fn set_net_label_sides(&mut self, turns: &[(usize, NetLabelSide)]) -> bool {
        // Written only when a name moves, so turning labels that already
        // read the right way is not an edit of the drawing.
        for (index, side) in turns {
            self.document.net_labels[*index].side = *side;
        }
        // The canvas keeps where each label stands by the drawing's
        // topology, so a name that moved asks it to look again.
        if !turns.is_empty() {
            self.invalidate_topology();
        }
        !turns.is_empty()
    }
    pub fn auto_place_junctions(&mut self) -> bool {
        let changed = junction_edit::auto_place_junctions(&mut self.document, &mut self.identity);
        if changed {
            self.invalidate_topology();
        }
        changed
    }
    pub fn remove_orphan_junctions(&mut self) -> usize {
        let removed = junction_edit::remove_orphan_junctions(&mut self.document);
        if removed > 0 {
            self.invalidate_topology();
        }
        removed
    }
    /// [`Self::remove_orphan_junctions`] then [`Self::auto_place_junctions`],
    /// with the junction rule built once. Returns how many dots went and
    /// whether any were added.
    pub fn update_wire_junctions(&mut self) -> (usize, bool) {
        let (removed, placed) =
            junction_edit::update_junctions(&mut self.document, &mut self.identity);
        if removed > 0 {
            self.invalidate_topology();
        }
        if placed {
            self.invalidate_topology();
        }
        (removed, placed)
    }
}
