//! Portable symbol validation at the retained-source boundary.

use super::*;

/// An LTspice symbol with one pin, IN, beside a box.
const BUFFER_ASY: &[u8] = b"Version 4\nSymbolType CELL\nLINE Normal 0 0 32 0\nRECTANGLE Normal 0 0 32 32\nPIN 0 16 LEFT 8\nPINATTR PinName IN\nPINATTR SpiceOrder 1\nSYMATTR Prefix X\n";

#[test]
fn retained_graphics_and_electrical_contracts_survive_json_without_losing_validation() {
    let pins = vec![SymbolPinDefinition::new(
        "IN",
        SymbolElectricalType::Analog,
        PortDirection::In,
        SymbolPinSide::Left,
        1,
    )];
    let mut definition = ModelBoundSymbolDefinition::new(
        SymbolIdentity::new("symbols", "buffer", 1, "symbol:symbols:buffer:1"),
        SymbolSourceContract::existing_schematic_pins(
            "schematic",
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
            model: None,
            template: "X{name} {nodes} {model}".to_owned(),
            parameter_order: Vec::new(),
        },
        GeneratedSymbolViews {
            symbol: true,
            parameter_form: false,
            simulation_test_fixture: false,
        },
    );
    definition.imported_graphic = Some(
        ImportedGraphicSource::from_bytes(
            ImportedGraphicFormat::LtspiceAsy,
            "buffer.asy",
            BUFFER_ASY,
        )
        .unwrap(),
    );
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
    changed.imported_graphic.as_mut().unwrap().shapes.clear();
    assert_eq!(
        changed.validate(),
        Err(SymbolDefinitionError::Import(
            "retained typed graphic does not match its source".to_owned(),
        ))
    );
    let mut changed = restored;
    changed.pins[0].direction = PortDirection::Out;
    assert!(matches!(
        changed.validate(),
        Err(SymbolDefinitionError::SourcePinMismatch(_))
    ));
}

#[test]
fn an_ltspice_symbol_is_read_within_its_limit_and_nothing_else_is() {
    let oversized = vec![b' '; MAX_IMPORTED_GRAPHIC_BYTES + 1];
    assert_eq!(
        ImportedGraphicSource::from_bytes(
            ImportedGraphicFormat::LtspiceAsy,
            "large.asy",
            &oversized
        ),
        Err(SymbolDefinitionError::Import(
            "large.asy: graphic source exceeds the 1048576-byte limit".to_owned(),
        )),
    );
    assert_eq!(
        ImportedGraphicSource::from_bytes(
            ImportedGraphicFormat::LtspiceAsy,
            "drawing.asy",
            b"<svg><rect/></svg>",
        ),
        Err(SymbolDefinitionError::Import(
            "drawing.asy is not an LTspice symbol".to_owned(),
        )),
    );
    let read = ImportedGraphicSource::from_bytes(
        ImportedGraphicFormat::LtspiceAsy,
        "buffer.asy",
        BUFFER_ASY,
    )
    .unwrap();
    assert_eq!(read.primitive_count, 2);
    assert_eq!(read.pin_anchors.len(), 1);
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
