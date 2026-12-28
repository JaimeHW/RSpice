//! Portable symbol validation at the retained-source boundary.

use super::*;

/// A definition keeps the file its symbol was drawn from through JSON, no
/// larger than its limit, and its pins stay those of its source.
#[test]
fn retained_graphics_and_electrical_contracts_survive_json_without_losing_validation() {
    let pins = vec![SymbolPinDefinition::new(
        "IN",
        SymbolElectricalType::Analog,
        PortDirection::In,
        SymbolPinSide::Left,
        1,
    )];
    let model =
        SymbolModelReference::new("vendor", "BUFFER").with_source_path("/models/buffer.lib");
    let mut definition = ModelBoundSymbolDefinition::new(
        SymbolIdentity::new("symbols", "buffer", 1, "symbol:symbols:buffer:1"),
        SymbolSourceContract::model(
            model.clone(),
            pins.iter().map(SymbolPinDefinition::port_spec).collect(),
        ),
        pins,
        SymbolGraphicTemplate::RectangularIc,
        SymbolParameterForm {
            revision: 1,
            sections: Vec::new(),
        },
        SymbolNetlistBinding {
            device_prefix: "X".to_owned(),
            model: Some(model),
            template: "X{name} {nodes} {model}".to_owned(),
            parameter_order: Vec::new(),
        },
    );
    definition.imported_graphic = Some(ImportedGraphicSource {
        format: ImportedGraphicFormat::LtspiceAsy,
        source_name: "buffer.asy".to_owned(),
        source: "Version 4\nPIN 0 16 LEFT 8\nPINATTR PinName IN\n".to_owned(),
    });
    definition.validate().unwrap();
    let restored = ModelBoundSymbolDefinition::from_json_bytes(
        &serde_json::to_vec(&definition).unwrap(),
        "buffer.rspicesym",
    )
    .unwrap();
    assert_eq!(restored, definition);
    assert_eq!(
        restored.validation_digest().unwrap(),
        definition.validation_digest().unwrap()
    );

    let mut changed = restored.clone();
    changed.imported_graphic.as_mut().unwrap().source = " ".repeat(MAX_IMPORTED_GRAPHIC_BYTES + 1);
    assert_eq!(
        changed.validate(),
        Err(SymbolDefinitionError::Import(
            "buffer.asy is larger than the 1048576 bytes a symbol's file may have".to_owned(),
        ))
    );
    let mut changed = restored;
    changed.pins[0].direction = PortDirection::Out;
    assert!(matches!(
        changed.validate(),
        Err(SymbolDefinitionError::SourcePinMismatch(_))
    ));
}

/// An imported symbol's terminal names keep their meaning in portable form,
/// and a name that is already portable is left alone.
#[test]
fn imported_terminal_names_take_a_portable_spelling() {
    for (name, portable) in [
        ("In+", "In_p"),
        ("In-", "In_n"),
        ("+IN", "p_IN"),
        ("V-", "V_n"),
        ("EN/SD", "EN_SD"),
        ("1", "p1"),
        ("OUT", "OUT"),
        ("a__b_", "a__b_"),
    ] {
        assert_eq!(portable_terminal_name(name), portable, "{name}");
    }
}
