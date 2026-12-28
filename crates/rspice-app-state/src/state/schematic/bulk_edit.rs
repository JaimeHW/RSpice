//! Editor selection after a validated design-owned bulk edit.
use crate::state::SchematicState;
pub use rspice_design::schematic::owned::bulk_edit::{
    SelectionBulkProperty, SelectionBulkUnsetBehavior, mutate_component, parameter_key_from_filter,
    validate_bulk_value,
};

/// Replace each expected instance by its edited candidate as one undo step.
/// Returns how many instances changed.
pub fn replace_components(
    schematic: &mut SchematicState,
    edits: Vec<(crate::state::Component, crate::state::Component)>,
    description: &str,
) -> Result<usize, String> {
    if schematic.session.read_only {
        return Err("The active schematic is read-only.".to_owned());
    }
    let edit = rspice_design::schematic::owned::bulk_edit::replace_components(
        &mut schematic.design,
        edits,
        description,
    )?;
    schematic.finish_document_edit(edit.committed);
    Ok(edit.value)
}
