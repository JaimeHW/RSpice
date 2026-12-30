//! Create hierarchy, undone and redone as one project step.
//!
//! Extraction rewrites the parent schematic, publishes a new library cell and
//! opens its child schematic. Each direction refuses unless the parent, the
//! child and the generated cell are still the ones the step recorded, and
//! unless no other schematic has come to reference the master. The open tabs
//! are where the reader is looking, so they refuse nothing: the step closes
//! the tab it opened, or opens it again, and leaves every other tab.

use super::*;

/// Creating a previously absent master can silently resolve an authored
/// dangling instance in any open schematic. That is outside the extraction
/// transaction, so fail before publishing the new cell.
pub fn validate_hierarchy_target_unreferenced(
    state: &Model,
    target: &CellViewRef,
) -> Result<(), String> {
    let references_target = |schematic: &rspice_design::schematic::document::SchematicDocument| {
        schematic_references_master(schematic, &target.library, &target.cell)
    };
    if references_target(state.schematic.document())
        || state
            .workspace
            .content
            .schematic_buffers
            .values()
            .any(|schematic| references_target(schematic.document()))
    {
        return Err(format!(
            "Cell '{}/{}' is already referenced by an open schematic and cannot be created implicitly by hierarchy extraction.",
            target.library, target.cell
        ));
    }
    Ok(())
}

impl HierarchyExtractionRecord {
    /// The design content alone decides whether this step still describes the
    /// session. Undo brings the document it restores forward itself, so
    /// requiring it to already be there would refuse the one gesture the
    /// operator just made: ascend, then undo the ascent.
    pub(super) fn after_design_matches(&self, state: &Model) -> bool {
        schematic_matches(state, &self.parent_ref, &self.after_parent)
            && schematic_matches(state, &self.target_schematic_ref, &self.child)
            && target_cell_matches(state, &self.target_schematic_ref, &self.target_cell)
    }

    pub(super) fn before_design_matches(&self, state: &Model) -> bool {
        schematic_matches(state, &self.parent_ref, &self.before_parent)
            && state
                .library_manager
                .get_library(&self.target_schematic_ref.library)
                .and_then(|library| library.get_cell(&self.target_schematic_ref.cell))
                .is_none()
            && !state
                .workspace
                .content
                .schematic_buffers
                .contains_key(&self.target_schematic_ref.key())
    }

    pub(super) fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "Create hierarchy cannot be {operation} while the project is open read-only."
            ));
        }
        for library_name in [&self.parent_ref.library, &self.target_schematic_ref.library] {
            let library = state
                .library_manager
                .get_library(library_name)
                .ok_or_else(|| format!("Library '{library_name}' no longer exists."))?;
            if library.read_only {
                return Err(format!(
                    "Create hierarchy cannot be {operation} because library '{library_name}' is read-only."
                ));
            }
        }
        if schematic_read_only(state, &self.parent_ref)
            || (self.after_design_matches(state)
                && schematic_read_only(state, &self.target_schematic_ref))
        {
            return Err(format!(
                "Create hierarchy cannot be {operation} because an affected schematic is read-only."
            ));
        }
        if has_external_master_reference(state, self) {
            return Err(format!(
                "Create hierarchy cannot be {operation} because another schematic now references {}/{}.",
                self.target_schematic_ref.library, self.target_schematic_ref.cell
            ));
        }
        Ok(())
    }

    pub(super) fn apply_before(
        &mut self,
        state: &mut Model,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        if !self.after_design_matches(state) {
            return Err("Create hierarchy cannot be undone because its parent, child, or generated symbol changed.".to_owned());
        }
        self.validate_mutation(state, "undone")?;
        self.child_template = schematic_clone(state, &self.target_schematic_ref)
            .ok_or_else(|| "The generated child schematic is no longer open.".to_owned())?;
        self.target_cell = state
            .library_manager
            .get_library(&self.target_schematic_ref.library)
            .and_then(|library| library.get_cell(&self.target_schematic_ref.cell))
            .cloned()
            .ok_or_else(|| "The generated hierarchy cell no longer exists.".to_owned())?;
        let mut library = state
            .library_manager
            .edit_library(&self.target_schematic_ref.library)
            .ok_or_else(|| "The target library no longer exists.".to_owned())?;
        if !library.remove_cell(&self.target_schematic_ref.cell) {
            return Err("The generated hierarchy cell no longer exists.".to_owned());
        }
        state
            .workspace
            .remove_schematic_editor(&self.target_schematic_ref.key());
        apply_design_snapshot(state, &self.parent_ref, &self.before_parent)?;
        library_operation::restore_tabs(
            &mut state.workspace.content,
            &state.library_manager,
            &self.tabs_after,
            &self.tabs_before,
        );
        bring_forward(state, &self.parent_ref, &[&self.parent_ref]);
        effects.restore_active_schematic = true;
        Ok(())
    }

    pub(super) fn apply_after(
        &self,
        state: &mut Model,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        if !self.before_design_matches(state) {
            return Err(
                "Create hierarchy cannot be redone because the source or destination changed."
                    .to_owned(),
            );
        }
        self.validate_mutation(state, "redone")?;
        let mut library = state
            .library_manager
            .edit_library(&self.target_schematic_ref.library)
            .ok_or_else(|| "The target library no longer exists.".to_owned())?;
        library.add_cell(self.target_cell.clone());
        apply_design_snapshot(state, &self.parent_ref, &self.after_parent)?;
        state
            .workspace
            .insert_schematic_editor(self.target_schematic_ref.key(), self.child_template.clone());
        library_operation::restore_tabs(
            &mut state.workspace.content,
            &state.library_manager,
            &self.tabs_before,
            &self.tabs_after,
        );
        bring_forward(
            state,
            &self.target_open_ref,
            &[&self.parent_ref, &self.target_open_ref],
        );
        effects.restore_active_schematic = true;
        Ok(())
    }
}

/// Whether the drawing `reference` holds the design recorded as `expected`.
/// The wire-to-pin connections are no part of the design: they are rebuilt
/// whenever a drawing is opened.
fn schematic_matches(state: &Model, reference: &CellViewRef, expected: &KeptDrawing) -> bool {
    if state.workspace.content.active_schematic_reference() == *reference {
        expected.is_equal_document(state.schematic.document())
    } else {
        state
            .workspace
            .content
            .schematic_buffers
            .get(&reference.key())
            .is_some_and(|schematic| expected.is_equal_document(schematic.document()))
    }
}

pub(super) fn apply_design_snapshot(
    state: &mut Model,
    reference: &CellViewRef,
    drawing: &KeptDrawing,
) -> Result<(), String> {
    let snapshot = &drawing.snapshot();
    if state.workspace.content.active_schematic_reference() == *reference {
        state.schematic.apply_snapshot(snapshot);
        state
            .workspace
            .insert_schematic_editor(reference.key(), state.schematic.clone());
        return Ok(());
    }
    let mut schematic = state
        .workspace
        .schematic_editor_mut(&reference.key())
        .ok_or_else(|| {
            format!(
                "Schematic '{}' is no longer open.",
                reference.display_path()
            )
        })?;
    schematic.editor.apply_snapshot(snapshot);
    Ok(())
}

fn schematic_clone(state: &Model, reference: &CellViewRef) -> Option<SchematicState> {
    if state.workspace.content.active_schematic_reference() == *reference {
        Some(state.schematic.clone())
    } else {
        state.workspace.clone_schematic_editor(&reference.key())
    }
}

/// Put the open document `front` in front, at the occurrence its tab was
/// opened at, and mark each of `changed` unsaved.
fn bring_forward(state: &mut Model, front: &CellViewRef, changed: &[&CellViewRef]) {
    let content = &mut state.workspace.content;
    for open in &mut content.open_views {
        if changed.contains(&&open.reference) {
            open.dirty = true;
        }
    }
    content.active_view = front.clone();
    content.project_active_occurrence();
}

fn has_external_master_reference(state: &Model, record: &HierarchyExtractionRecord) -> bool {
    let target_library = record.target_schematic_ref.library.as_str();
    let target_cell = record.target_schematic_ref.cell.as_str();
    let is_external =
        |key: &str| key != record.parent_ref.key() && key != record.target_schematic_ref.key();
    let references_target = |schematic: &rspice_design::schematic::document::SchematicDocument| {
        schematic_references_master(schematic, target_library, target_cell)
    };

    state
        .workspace
        .content
        .schematic_buffers
        .iter()
        .any(|(key, schematic)| is_external(key) && references_target(schematic.document()))
        || (is_external(&state.workspace.content.active_schematic_reference().key())
            && references_target(state.schematic.document()))
}

fn schematic_references_master(
    schematic: &rspice_design::schematic::document::SchematicDocument,
    target_library: &str,
    target_cell: &str,
) -> bool {
    schematic.components.iter().any(|component| {
        component.kind == ComponentType::CellInstance
            && component.library_cell.as_ref().is_some_and(|binding| {
                binding.library == target_library && binding.cell == target_cell
            })
    })
}

fn target_cell_matches(state: &Model, reference: &CellViewRef, expected: &Cell) -> bool {
    let Some(actual) = state
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
    else {
        return false;
    };
    normalized_cell(actual) == normalized_cell(expected)
}

fn normalized_cell(cell: &Cell) -> Option<serde_json::Value> {
    let mut cell = cell.clone();
    for view in cell.views.values_mut() {
        view.modified = false;
        view.file_path = None;
    }
    serde_json::to_value(cell).ok()
}
