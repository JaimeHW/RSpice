//! An LTspice symbol's drawing put on the definition it binds.

use super::*;

/// `definition`, drawn as the LTspice symbol `bytes` (the file
/// `source_name`) draws it: the symbol's shapes, and its pins where the
/// symbol stands them, one for each pin of the definition.
pub fn with_ltspice_drawing(
    bytes: &[u8],
    source_name: &str,
    mut definition: ModelBoundSymbolDefinition,
) -> Result<ModelBoundSymbolDefinition, SymbolDefinitionError> {
    definition.imported_graphic = Some(ImportedGraphicSource::from_bytes(
        ImportedGraphicFormat::LtspiceAsy,
        source_name,
        bytes,
    )?);
    validate_import_pin_anchors(&definition)?;
    definition.validate()?;
    Ok(definition)
}
