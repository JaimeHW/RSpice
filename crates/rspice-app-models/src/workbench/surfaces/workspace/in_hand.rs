//! What the workspace's commands act on: the part in hand, and the model
//! file the navigator shows.

use rspice_app_state::workbench::app::schematic::placement::schematic_to_place_on;

use crate::state::part_placement::PartPlacement;
use crate::workbench::app_state::Model;

use super::ModelsWorkspace;
use super::catalog::{Catalog, PartRow, SourceKey};

impl ModelsWorkspace {
    /// The model file whose parts the page lists, by its library.
    pub(crate) fn file_shown(&self) -> Option<&str> {
        match &self.scope {
            SourceKey::File(library) => Some(library),
            _ => None,
        }
    }

    /// The part in hand, as the catalog last drawn lists it.
    pub(crate) fn part_in_hand(&self) -> Option<&PartRow> {
        self.catalog.as_ref()?.part(self.selected.as_deref()?)
    }

    /// How the part in hand is placed, or why the design cannot place it;
    /// none while no part is in hand.
    pub(crate) fn part_in_hand_placement(
        &self,
        model: &Model,
    ) -> Option<Result<PartPlacement, String>> {
        Some(placement(
            self.part_in_hand()?,
            self.catalog.as_ref()?,
            model,
        ))
    }
}

/// How `part` is placed, or why the design cannot place it: what is wrong
/// with the part first, then that the project has no schematic to take it.
pub(super) fn placement(
    part: &PartRow,
    catalog: &Catalog,
    model: &Model,
) -> Result<PartPlacement, String> {
    if part.is_undefined() {
        return Err(format!(
            "No model file of the project defines {}.",
            part.name
        ));
    }
    if !part.runs {
        return Err(format!(
            "A run reads the copy in {}, so the design places that one.",
            copy_read(part, catalog).unwrap_or("a file read earlier")
        ));
    }
    let placement = part
        .placement(&model.model_library_manager)
        .unwrap_or_else(|| {
            Err("A bare device is placed from the Design workspace's part picker.".to_owned())
        })?;
    if schematic_to_place_on(model).is_none() {
        return Err("Open a schematic to place this part.".to_owned());
    }
    Ok(placement)
}

/// The name of the file whose copy of `part` a run reads.
pub(super) fn copy_read<'a>(part: &PartRow, catalog: &'a Catalog) -> Option<&'a str> {
    catalog
        .parts
        .iter()
        .find(|other| other.runs && other.name.eq_ignore_ascii_case(&part.name))
        .map(|other| other.source_name.as_str())
}
