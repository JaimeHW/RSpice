//! The name an export of the design proposes, read from the model alone, so
//! the netlist, every deck saved from it and every drawing exported of it
//! propose names by one rule.

use super::Model;

impl Model {
    /// The name an export proposes before its extension: the schematic file's
    /// own name when it is one, otherwise the cell the active test runs, which
    /// is the cell the deck exports even where the reader has descended into a
    /// block of it, with the view where the cell has more than one kind
    /// ("amp_testbench"); `fallback` only when there is neither. Inside a
    /// project there is no schematic file, and every export used to propose the
    /// fallback.
    pub fn export_file_stem(&self, fallback: &str) -> String {
        self.drawing_file_stem(&self.plan_root_reference(), fallback)
    }

    /// The name an export of the drawing `reference` proposes before its
    /// extension, by the rule [`Self::export_file_stem`] names the design's
    /// netlist by: the schematic file's own name when it is one, otherwise the
    /// cell, with the view where it is not the schematic ("amp_testbench");
    /// `fallback` only when there is neither.
    pub fn drawing_file_stem(
        &self,
        reference: &crate::state::CellViewRef,
        fallback: &str,
    ) -> String {
        if let Some(stem) = self
            .schematic
            .session
            .current_file
            .as_ref()
            .and_then(|path| path.file_stem())
        {
            return stem.to_string_lossy().into_owned();
        }
        match (reference.cell.trim(), reference.view.trim()) {
            ("", _) => fallback.to_owned(),
            (cell, "" | "schematic") => cell.to_owned(),
            (cell, view) => format!("{cell}_{view}"),
        }
    }
}
