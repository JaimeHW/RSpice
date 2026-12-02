//! Typed placement and orientation changes on the live schematic owner.
use super::super::{
    component::{Component, LibraryCellInstance},
    component_edit::{self, ComponentModelOverride, ComponentPlacement, SelectionTransform},
    component_type::ComponentType,
    junction_edit,
    label_side::net_label_side_at,
    net_label::{NetLabelKind, NetLabelSide},
    selection::Selection,
};
use super::Schematic;
use crate::resolved_symbol::ResolvedCellSymbol;
use rspice_design_model::Point;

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
    pub fn transform_selection(
        &mut self,
        selection: &Selection,
        pivot: Point,
        terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
        transform: SelectionTransform,
    ) -> bool {
        let changed = component_edit::transform_selection(
            &mut self.document,
            selection,
            pivot,
            terminal_points_for,
            transform,
        );
        if changed {
            self.invalidate_topology();
        }
        changed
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
    /// Stand the name of each of `labels` away from the pin or wire end it
    /// stands on ([`net_label_side_at`]); a label on the middle of a wire,
    /// or one things reach from more than one side, keeps its side. A
    /// rail's name follows its symbol and is left alone. `symbol` gives the
    /// authored symbol a library cell instance is drawn with. Says whether
    /// any name moved.
    pub fn turn_net_labels_to_attachment<'s>(
        &mut self,
        labels: &[u64],
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> bool {
        let turns: Vec<(usize, NetLabelSide)> = self
            .document
            .net_labels
            .iter()
            .enumerate()
            .filter(|(_, label)| labels.contains(&label.id) && label.kind.supply_glyph().is_none())
            .filter_map(|(index, label)| {
                net_label_side_at(&self.document, label.pos, &symbol)
                    .filter(|side| *side != label.side)
                    .map(|side| (index, side))
            })
            .collect();
        // Written only when a name moves, so turning labels that already
        // read the right way is not an edit of the drawing.
        for (index, side) in &turns {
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
