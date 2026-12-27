//! What the deletion of a symbol does to the instances drawing it.
//!
//! An instance draws its master's symbol, so it is drawn anew once that
//! symbol is deleted. The deletion settles that itself: a cell whose
//! schematic has ports gets its generated symbol at once, rather than with
//! the next frame that shows the schematic, and each wire end follows its pin
//! to where the instance draws it now. The deletion's own step of Undo then
//! holds the symbol, the one that took its place and the sheets.

use super::Model;
use super::schematic_sync::{SheetSteps, named_ports};
use crate::state::{CellViewRef, SymbolDocument, SymbolResolver};
use crate::workbench::app_state::cell_usage::{drawn_symbol_view, places};
use crate::workbench::app_state::design_history::schematic_for_reference;
use rspice_design::symbol::generated::GENERATED_SYMBOL_VIEW;
use std::collections::BTreeMap;

/// The symbol the placed instances of its cell drew until it was deleted.
#[derive(Debug, Clone)]
pub struct DeletedSymbol {
    view: CellViewRef,
    /// As it was drawn, or `None` where it could not be read.
    drawn: Option<SymbolDocument>,
}

impl Model {
    /// `view` as the instances of its cell draw it, or `None` where they do
    /// not: it is no symbol, or not the one they draw. Read before it is
    /// deleted, for [`Self::redraw_instances_of`].
    #[must_use]
    pub fn symbol_instances_draw(&self, view: &CellViewRef) -> Option<DeletedSymbol> {
        let cell = self
            .library_manager
            .get_library(&view.library)?
            .get_cell(&view.cell)?;
        let drawn =
            drawn_symbol_view(cell).filter(|drawn| drawn.name.eq_ignore_ascii_case(&view.view))?;
        Some(DeletedSymbol {
            view: view.clone(),
            drawn: SymbolDocument::load_from_view(drawn).ok(),
        })
    }

    /// Draw every placed instance of `deleted`'s cell without that symbol.
    ///
    /// Run before the deletion's revision is published, so its step of Undo
    /// holds what this changes.
    pub fn redraw_instances_of(&mut self, deleted: &DeletedSymbol) {
        self.generate_missing_symbol(&deleted.view);
        let redrawn = self.placed_symbol(&deleted.view);
        self.carry_placed_instances(
            &deleted.view,
            deleted.drawn.as_ref(),
            redrawn.as_ref(),
            &BTreeMap::new(),
            SheetSteps::Project,
        );
    }

    /// Give the cell of `symbol` the symbol generated from its schematic's
    /// ports, where it has ports and no symbol of that name.
    fn generate_missing_symbol(&mut self, symbol: &CellViewRef) {
        let missing = self
            .library_manager
            .get_library(&symbol.library)
            .and_then(|library| library.get_cell(&symbol.cell))
            .is_some_and(|cell| cell.get_view(GENERATED_SYMBOL_VIEW).is_none());
        let schematic = CellViewRef::new(
            &symbol.library,
            &symbol.cell,
            crate::state::workspace::DEFAULT_SCHEMATIC_VIEW,
        );
        let Some((ports, named)) = schematic_for_reference(self, &schematic)
            .filter(|_| missing)
            .map(|drawing| {
                let document = drawing.document();
                (document.interface_ports(), named_ports(document))
            })
            .filter(|(ports, _)| !ports.is_empty())
        else {
            return;
        };
        if let Err(error) = self.add_generated_symbol(&schematic, &ports, named) {
            self.report_warning("Symbol not generated", error);
        }
    }

    /// The symbol a placed instance of `symbol`'s cell draws now, or `None`
    /// where the cell is placed nowhere.
    fn placed_symbol(&self, symbol: &CellViewRef) -> Option<SymbolDocument> {
        let binding = self.drawings().into_iter().find_map(|drawing| {
            drawing
                .document
                .components
                .iter()
                .find(|component| places(component, &symbol.library, &symbol.cell, None))
                .and_then(|component| component.library_cell.clone())
        })?;
        SymbolResolver::new(
            &self.library_manager,
            &self.workspace.content.schematic_buffers,
        )
        .resolve_binding(&binding)
        .map(|resolved| resolved.document().clone())
    }
}
