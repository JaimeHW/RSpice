//! What is wired to a part whose pins an edit redraws where it stands: a
//! converter given other bits, or an instance of a cell whose symbol changed.

use super::super::*;
use crate::state::{CellViewRef, SheetCatalog, SheetId, SymbolDocument};
use rspice_design::schematic::history::SchematicSnapshot;
use rspice_design::schematic::kept_nets::NetChange;
use rspice_design::schematic::moved_pins::MovedPins;
use rspice_design::schematic::owned::{BeforeMove, Schematic, SheetRoom};
use rspice_design::symbol::edit::{moved_instance_pins, placed_pins};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

/// The sheet each object of one drawing stands on. One no sheet claims
/// stands on the sheet in view, which is where the canvas draws it.
#[derive(Debug, Clone, Default)]
pub struct SheetMembership {
    assigned: BTreeMap<u64, SheetId>,
    in_view: Option<SheetId>,
}

impl SheetMembership {
    pub fn of(catalog: Option<&SheetCatalog>) -> Self {
        catalog.map_or_else(Self::default, |catalog| Self {
            assigned: catalog.object_assignments().clone(),
            in_view: catalog.active_sheet_id(),
        })
    }

    pub(crate) fn sheet(&self, id: u64) -> Option<SheetId> {
        self.assigned.get(&id).copied().or(self.in_view)
    }

    pub(crate) fn in_view(&self) -> Option<SheetId> {
        self.in_view
    }

    /// Whether the object stands on a sheet that is not the one in view.
    pub fn out_of_view(&self, id: u64) -> bool {
        self.sheet(id) != self.in_view
    }
}

/// One drawing as each of its sheets shows it. The sheets share their
/// coordinates, so what an edit finds by where it stands it must look for on
/// the part's own sheet.
pub struct SheetDocuments<'a> {
    document: &'a SchematicDocument,
    sheets: SheetMembership,
    by_sheet: BTreeMap<Option<SheetId>, SheetDocument>,
}

#[derive(Default)]
struct SheetDocument {
    document: OnceCell<SchematicDocument>,
    names_elsewhere: OnceCell<Vec<String>>,
}

impl<'a> SheetDocuments<'a> {
    pub fn of(document: &'a SchematicDocument, sheets: SheetMembership) -> Self {
        let mut by_sheet = BTreeMap::new();
        by_sheet.entry(sheets.in_view).or_default();
        for sheet in sheets.assigned.values() {
            by_sheet.entry(Some(*sheet)).or_default();
        }
        Self {
            document,
            sheets,
            by_sheet,
        }
    }

    /// The drawing with only what stands on the sheet of the part `id`.
    pub(crate) fn with_part(&self, id: u64) -> &SchematicDocument {
        let sheet = self.sheets.sheet(id);
        let Some(shown) = self
            .by_sheet
            .get(&sheet)
            .filter(|_| self.by_sheet.len() > 1)
        else {
            return self.document;
        };
        shown.document.get_or_init(|| {
            let mut shown = Schematic::from_document(self.document.clone());
            // What was taken out of the copy is never put back.
            let _ = shown.take_hidden_wire_topology(|id| self.sheets.sheet(id) != sheet);
            shown.into_document()
        })
    }

    /// The names of the parts that stand on other sheets than the part `id`.
    pub(crate) fn names_elsewhere(&self, id: u64) -> &[String] {
        let sheet = self.sheets.sheet(id);
        let Some(shown) = self.by_sheet.get(&sheet) else {
            return &[];
        };
        shown.names_elsewhere.get_or_init(|| {
            let parts = self.document.components.iter();
            parts
                .filter(|part| self.sheets.sheet(part.id) != sheet)
                .map(|part| part.name.clone())
                .collect()
        })
    }
}

/// A change of the symbol the instances of one cell draw.
#[derive(Debug, Clone, Copy)]
pub struct SymbolChange<'a> {
    pub symbol: &'a CellViewRef,
    pub stood: &'a SymbolDocument,
    /// `None` when the cell has no symbol left: its instances then draw the
    /// block of their pins.
    pub drawn: Option<&'a SymbolDocument>,
    /// The new name of each pin the change renamed, by its old one.
    pub renames: &'a BTreeMap<String, String>,
}

/// The parts whose wiring could not follow a change of their symbol.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnfollowedWiring {
    /// Following the pins would have joined two nets or parted one, so the
    /// wires on the pins that moved were left where they stood.
    pub left: BTreeSet<u64>,
    /// A pin now stands on a wire or pin it was not connected to.
    pub touching: BTreeSet<u64>,
}

impl SchematicState {
    /// See [`rspice_design::schematic::owned::Schematic::put_components`].
    pub(crate) fn put_components(&mut self, components: Vec<Component>) {
        self.design.put_components(components);
    }

    /// See [`rspice_design::schematic::owned::Schematic::replaced_components`].
    pub(crate) fn replaced_components(
        &self,
        edits: Vec<(Component, Component)>,
    ) -> Result<(Vec<Component>, usize), String> {
        self.design.replaced_components(edits)
    }

    /// Carry what is wired to each pin of `moved` from where the pin stood in
    /// `stood` to where it is, sheet by sheet, each with the `room` it has. A
    /// part that would join two nets or part one where it stands is set down
    /// near there instead; returns those parts. A net name something came to
    /// stand on takes a clear side. Refused, with the first two
    /// places it is about, when no place keeps the nets: the caller then
    /// takes the edit back.
    pub fn follow_redrawn_parts(
        &mut self,
        stood: &SchematicSnapshot,
        moved: &MovedPins,
        sheets: &SheetMembership,
        room: impl Fn(Option<SheetId>) -> SheetRoom,
        symbols: &SchematicSymbolContext,
    ) -> Result<BTreeSet<u64>, NetChange> {
        let pins = |part: &Component| symbols.terminal_points(part);
        let mut gave_way = BTreeSet::new();
        self.on_each_sheet_of(moved, sheets, |schematic, sheet, moved, scope| {
            let before = schematic
                .design
                .before_move_from(stood, Default::default(), pins);
            let room = Some(room(sheet));
            let settled = schematic
                .design
                .settle_redrawn_parts(&before, moved, room, pins)?;
            schematic.tidy_moved_parts(&before, &settled.moved, pins, scope);
            schematic.design.follow_net_labels_since(
                stood,
                |id| sheets.sheet(id) != sheet,
                |part| symbols.resolved_symbol(part),
            );
            gave_way.extend(settled.gave_way);
            Ok(())
        })?;
        Ok(gave_way)
    }

    /// Carry what is wired to the pins of the instances `change` redraws to
    /// where the pins are now, from the drawing as `stood` has it. `None`
    /// when it moved no pin.
    ///
    /// The change is made in another document, so it is never refused here:
    /// the wires on an instance they cannot follow without joining two nets
    /// or parting one stay where they were.
    pub fn follow_symbol_change(
        &mut self,
        stood: &SchematicSnapshot,
        change: SymbolChange<'_>,
        sheets: &SheetMembership,
        symbols: &SchematicSymbolContext,
    ) -> Option<UnfollowedWiring> {
        let moved = moved_instance_pins(
            &stood.components,
            &self.document().components,
            change.symbol,
            change.stood,
            change.drawn,
            change.renames,
        );
        if moved.is_empty() {
            return None;
        }
        let pins = |symbol: Option<&SymbolDocument>, part: &Component| {
            placed_pins(part, change.symbol, symbol).map_or_else(
                || symbols.terminal_points(part),
                |pins| pins.into_iter().map(|(_, point)| point).collect(),
            )
        };
        let mut unfollowed = UnfollowedWiring::default();
        let followed: Result<(), NetChange> =
            self.on_each_sheet_of(&moved, sheets, |schematic, _, moved, scope| {
                let before = schematic
                    .design
                    .before_move_from(stood, Default::default(), |part| {
                        pins(Some(change.stood), part)
                    });
                let drawn = |part: &Component| pins(change.drawn, part);
                schematic.follow_what_can(&before, moved, drawn, scope, &mut unfollowed);
                Ok(())
            });
        debug_assert!(followed.is_ok());
        self.session.is_dirty = true;
        Some(unfollowed)
    }

    /// Carry the wiring of `moved` on one sheet, taking the parts a net
    /// change is about off their wires until the rest can follow.
    fn follow_what_can(
        &mut self,
        before: &BeforeMove,
        moved: &MovedPins,
        pins: impl Fn(&Component) -> Vec<Point> + Copy,
        scope: &ActiveSheetTopology,
        unfollowed: &mut UnfollowedWiring,
    ) {
        let parts = moved.parts().collect::<BTreeSet<_>>();
        let mut left = BTreeSet::new();
        let touching = loop {
            let tried = moved.taken_off(&left);
            self.design.put_wiring_back(before);
            self.design.follow_redrawn_parts(before, &tried, pins);
            let Some(change) = self.bridge_and_compare(before, &tried, pins) else {
                break BTreeSet::new();
            };
            let about = before.parts_on(change);
            let next = about
                .intersection(&parts)
                .filter(|part| !left.contains(part))
                .copied()
                .collect::<BTreeSet<_>>();
            if !next.is_empty() {
                left.extend(next);
            } else if left.len() < parts.len() {
                left.clone_from(&parts);
            } else {
                break about.intersection(&parts).copied().collect();
            }
        };
        self.tidy_moved_parts(before, moved, pins, scope);
        unfollowed.left.extend(left);
        unfollowed.touching.extend(touching);
    }

    /// Run `edit` for each sheet that holds a part of `moved`, with that
    /// sheet, its parts and the other sheets' objects out of reach.
    fn on_each_sheet_of<E>(
        &mut self,
        moved: &MovedPins,
        sheets: &SheetMembership,
        mut edit: impl FnMut(
            &mut Self,
            Option<SheetId>,
            &MovedPins,
            &ActiveSheetTopology,
        ) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut done = Vec::new();
        for part in moved.parts() {
            let sheet = sheets.sheet(part);
            if done.contains(&sheet) {
                continue;
            }
            done.push(sheet);
            let here = moved.only(|part| sheets.sheet(part) == sheet);
            self.with_active_wire_topology(
                |id| sheets.sheet(id) != sheet,
                |schematic, scope| edit(schematic, sheet, &here, scope),
            )?;
        }
        Ok(())
    }
}
