//! The drawings of the project while somebody else draws on them too.

use std::ops::Range;

use rspice_design::schematic::change::{Change, Conflict, Pages};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::owned::Schematic;

use super::Model;
use crate::state::{SchematicState, ViewType};

type Terminals = Vec<(u64, String, crate::state::Point)>;

impl Model {
    /// The key of the drawing in front, while one is.
    pub fn drawing_in_front(&self) -> Option<String> {
        let content = &self.workspace.content;
        content
            .active_view_type()
            .is_some_and(|view| matches!(view, ViewType::Schematic | ViewType::Testbench))
            .then(|| content.active_schematic_reference().key())
    }

    /// The drawing under `key`.
    pub fn drawing_under(&self, key: &str) -> Option<&Schematic> {
        if self.drawing_in_front().as_deref() == Some(key) {
            Some(self.schematic.editor_ref().design)
        } else {
            self.workspace.content.schematic_buffers.get(key)
        }
    }

    /// Which page of the drawing under `key` each object is on.
    pub fn pages_of(&self, key: &str) -> Pages {
        let catalog = self.workspace.content.design_management.sheet_catalog(key);
        catalog.map_or_else(Pages::new, |catalog| catalog.object_assignments().clone())
    }

    /// The highest id of an object on any drawing of the project.
    pub fn highest_object_id(&self) -> u64 {
        let buffers = self.workspace.content.schematic_buffers.values();
        (buffers.map(Schematic::highest_id))
            .chain([self.schematic.editor_ref().design.highest_id()])
            .max()
            .unwrap_or_default()
    }

    /// Give new objects on every drawing ids from `range` while others draw
    /// too, on a drawing that is new here from `next` on; or any free one
    /// again. Returns how far the ids are given out.
    pub fn give_ids_from(&mut self, range: Option<&Range<u64>>, next: u64) -> u64 {
        let mut given = next;
        if !self.schematic.editor_ref().design.gives_ids_from(range) {
            self.schematic.give_ids_from(range.cloned(), next);
        }
        let buffers = &self.workspace.content.schematic_buffers;
        let others: Vec<String> = (buffers.iter())
            .filter(|(_, drawing)| !drawing.gives_ids_from(range))
            .map(|(key, _)| key.clone())
            .collect();
        for key in others {
            if let Some(drawing) = self.workspace.content.schematic_buffers.get_mut(&key) {
                drawing.give_ids_from(range.cloned(), next);
            }
        }
        let buffers = self.workspace.content.schematic_buffers.values();
        for drawing in buffers.chain([self.schematic.editor_ref().design]) {
            given = given.max(drawing.identity_cursor());
        }
        given
    }

    /// Put into the drawing under `key`, whose objects are on `pages`, what
    /// somebody else did, whole or not at all. No undo takes it back.
    pub fn take_in_change(
        &mut self,
        key: &str,
        change: &Change,
        pages: Pages,
    ) -> Result<(), Conflict> {
        self.somebody_else(key, change, pages, |drawing, pages, terminals| {
            drawing.take_in(change, pages, terminals)
        })
    }

    /// [`Self::take_in_change`] where this application decides what the
    /// drawing is. Returns what came of the change.
    pub fn decide_on_change(&mut self, key: &str, change: &Change) -> Result<Change, Conflict> {
        let pages = self.pages_of(key);
        self.somebody_else(key, change, pages, |drawing, pages, terminals| {
            drawing.decide_on(change, pages, terminals)
        })
    }

    fn somebody_else<R>(
        &mut self,
        key: &str,
        change: &Change,
        mut pages: Pages,
        work: impl FnOnce(
            &mut SchematicState,
            &mut Pages,
            &dyn Fn(&SchematicDocument) -> Terminals,
        ) -> Result<R, Conflict>,
    ) -> Result<R, Conflict> {
        let in_front = self.drawing_in_front().as_deref() == Some(key);
        let held = if in_front {
            Some(std::mem::take(&mut self.schematic))
        } else {
            self.workspace.clone_schematic_editor(key)
        };
        let Some(mut drawing) = held else {
            return Err(Conflict {
                objects: change.objects().iter().map(|one| one.id).collect(),
                settings: change.settings().is_some(),
            });
        };
        let done = work(&mut drawing, &mut pages, &|document| {
            self.terminals_of(document)
        });
        if done.is_ok() {
            match (self.workspace.content).put_objects_on_sheets(key, &pages) {
                Ok(moved) => drawing.pass_over_pages(moved),
                Err(error) => log::warn!("The sheets of {key} could not be kept: {error}"),
            }
            drawing.set_live_sheet_assignments(pages);
        }
        if in_front {
            self.schematic = drawing;
        } else if done.is_ok() {
            self.workspace
                .insert_schematic_editor(key.to_owned(), drawing);
        }
        done
    }

    /// Every pin on `document`, where its symbol has it.
    fn terminals_of(&self, document: &SchematicDocument) -> Terminals {
        let symbols = self.symbol_context_of(document);
        (document.components.iter())
            .flat_map(|part| {
                (symbols.named_terminal_points(part).into_iter())
                    .map(move |(name, point)| (part.id, name, point))
            })
            .collect()
    }
}
