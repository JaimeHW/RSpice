//! Editor permission checks around design-owned named-net authority.
use crate::state::{SchematicState, SheetCatalog};
use rspice_design::schematic::owned::named_net;
pub use rspice_design::schematic::owned::named_net::{
    NamedNetTarget, NetMembership, label_names_net, net_name_eq,
};
/// `sheets` is the catalog of the drawing: the net is asked for sheet by
/// sheet.
pub fn validate_named_net_rename(
    schematic: &SchematicState,
    sheets: Option<&SheetCatalog>,
    target: &NamedNetTarget,
    candidate: &str,
) -> Result<String, String> {
    if schematic.session.read_only {
        return Err("The active schematic is read-only.".to_owned());
    }
    named_net::validate_named_net_rename(schematic.document(), sheets, target, candidate)
}
pub fn apply_named_net_rename(
    schematic: &mut SchematicState,
    sheets: Option<&SheetCatalog>,
    target: NamedNetTarget,
    candidate: String,
) -> Result<bool, String> {
    if schematic.session.read_only {
        return Err("The active schematic is read-only.".to_owned());
    }
    let design = &mut schematic.design;
    let Some(edit) = named_net::apply_named_net_rename(design, sheets, target, candidate)? else {
        return Ok(false);
    };
    schematic.finish_document_edit(edit.committed);
    Ok(edit.committed)
}
