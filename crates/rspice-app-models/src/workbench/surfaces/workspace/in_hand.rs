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
        let draft = |catalog: &Catalog| catalog.draft_in(&self.scope).is_some();
        match &self.scope {
            SourceKey::File(library) if !self.catalog.as_deref().is_some_and(draft) => {
                Some(library)
            }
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
        Some(placement(self.part_in_hand()?, model))
    }
}

/// How `part` is placed, or why the design cannot place it: what is wrong
/// with the part first, then that the project has no schematic to take it, or
/// that the one it would go on is read-only.
pub(super) fn placement(part: &PartRow, model: &Model) -> Result<PartPlacement, String> {
    if part.is_undefined() {
        return Err(format!(
            "No model file of the project defines {}.",
            part.name
        ));
    }
    if part.is_draft() {
        return Err(format!(
            "{} is not saved in this project yet. Save it before you place it.",
            part.name
        ));
    }
    if part.in_folder.is_some()
        && let Some(refusal) = model.folder_file_copy_refusal()
    {
        return Err(refusal);
    }
    let placement = part
        .placement(&model.model_library_manager)
        .unwrap_or_else(|| {
            Err("A bare device is placed from the Design workspace's part picker.".to_owned())
        })?;
    let schematic = schematic_to_place_on(model)
        .ok_or_else(|| "Open a schematic to place this part.".to_owned())?;
    match model.drawing_read_only_refusal(&schematic) {
        Some(refusal) => Err(refusal),
        None => Ok(placement),
    }
}

/// The name of the project's file whose copy of `part` a run reads now.
pub(super) fn copy_read<'a>(part: &PartRow, catalog: &'a Catalog) -> Option<&'a str> {
    let read = catalog.part_read(&part.name)?;
    Some(read.source_name.as_str())
}
