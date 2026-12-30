//! What somebody else does to a drawing that is open here.

use rspice_design::schematic::change::{Change, Conflict, Pages};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::owned::Schematic;

use crate::state::{Point, SchematicState};

/// Every pin of a drawing: its part, its name and where it is.
pub(crate) type Terminals = Vec<(u64, String, Point)>;

impl SchematicState {
    /// Put in what somebody else did. See [`Schematic::take_in`].
    pub(crate) fn take_in(
        &mut self,
        change: &Change,
        pages: &mut Pages,
        terminals: impl FnOnce(&SchematicDocument) -> Terminals,
    ) -> Result<(), Conflict> {
        self.somebody_else(|design| {
            design.take_in(change, pages)?;
            design.reconnect(change, pages, &terminals(design.document()));
            Ok(change.clone())
        })?;
        // Their numbers for the nets came with what they did.
        self.session.net_numbers_kept_at = Some(self.topology_version());
        Ok(())
    }

    /// [`Self::take_in`] for whoever decides what the drawing is. Returns what
    /// came of the change. See [`Schematic::decide_on`].
    pub(crate) fn decide_on(
        &mut self,
        change: &Change,
        pages: &mut Pages,
        terminals: impl FnOnce(&SchematicDocument) -> Terminals,
    ) -> Result<Change, Conflict> {
        let automatic = self.session.editor.automatic_junctions;
        self.somebody_else(|design| {
            design.decide_on(change, pages, |design, pages| {
                let _ = design.repair_document();
                design.reconnect(change, pages, &terminals(design.document()));
                design.settle_dots(change, pages, automatic);
            })
        })
    }

    /// Let `work` do to the drawing what somebody else did. What was begun
    /// here goes on, unless it is about an object that changed.
    fn somebody_else(
        &mut self,
        work: impl FnOnce(&mut Schematic) -> Result<Change, Conflict>,
    ) -> Result<Change, Conflict> {
        let (content, topology) = (self.content_version(), self.topology_version());
        let selected = (self.session.editor.selection).objects(self.design.document());
        let change = work(&mut self.design)?;
        let concerns = change.settings().is_some()
            || (change.objects().iter())
                .any(|one| selected.contains(&one.id) || one.is_about_a_port());
        if !concerns {
            self.design.pass_over(content, topology);
        }
        let editor = &mut self.session.editor;
        editor.selection.let_go(&change, self.design.document());
        editor.snap_engine.grid_size = self.design.document().grid_size;
        self.session.is_dirty = true;
        Ok(change)
    }

    /// The topology version that the numbers of the unnamed nets were kept at:
    /// keeping them is no edit.
    pub const fn net_numbers_kept_at(&self) -> Option<u64> {
        self.session.net_numbers_kept_at
    }

    /// The project moved the revision of the drawing's pages by `pages` for
    /// what somebody else did.
    pub(crate) fn pass_over_pages(&mut self, pages: u64) {
        self.design.pass_over_pages(pages);
    }
}
