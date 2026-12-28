//! An LTspice symbol's drawing put on the definition it binds.

use super::*;
use crate::foreign_schematic::{ltspice_symbol, parse_asy};

/// `definition`, drawn as the LTspice symbol `source` (the text of the file
/// `source_name`) draws it: the symbol's shapes, and its pins where the
/// symbol stands them, one for each pin of the definition.
pub fn with_ltspice_drawing(
    source: &str,
    source_name: &str,
    mut definition: ModelBoundSymbolDefinition,
) -> Result<ModelBoundSymbolDefinition, SymbolDefinitionError> {
    definition.imported_graphic = Some(ImportedGraphicSource {
        format: ImportedGraphicFormat::LtspiceAsy,
        source_name: source_name.to_owned(),
        source: source.to_owned(),
    });
    definition.validate()?;
    check_drawn_pins(&definition)?;
    Ok(definition)
}

/// The symbol the file `imported` draws, and its pins' names in the order of
/// the instance line.
pub(super) fn drawn_symbol(
    imported: &ImportedGraphicSource,
) -> Result<(SymbolDocument, Vec<String>), SymbolDefinitionError> {
    let ImportedGraphicFormat::LtspiceAsy = imported.format;
    parse_asy(&imported.source)
        .map(|symbol| ltspice_symbol(&symbol))
        .map_err(|error| {
            SymbolDefinitionError::Import(format!("{}: {error}", imported.source_name))
        })
}

/// Refuse a definition whose pins are not those its imported drawing has.
pub(super) fn check_drawn_pins(
    definition: &ModelBoundSymbolDefinition,
) -> Result<(), SymbolDefinitionError> {
    let Some(imported) = &definition.imported_graphic else {
        return Ok(());
    };
    let (_, names) = drawn_symbol(imported)?;
    let mut pins = definition.pins.iter().collect::<Vec<_>>();
    pins.sort_by_key(|pin| pin.order);
    let same = pins.len() == names.len()
        && (pins.iter().zip(&names))
            .all(|(pin, name)| pin.name.eq_ignore_ascii_case(&portable_terminal_name(name)));
    if same {
        Ok(())
    } else {
        Err(SymbolDefinitionError::Import(
            "the symbol's pins, in their SpiceOrder, are not the subcircuit's".to_owned(),
        ))
    }
}
