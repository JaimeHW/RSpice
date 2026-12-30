//! Component property mapping scenarios.

use super::*;
use crate::properties::PropertyCatalog;
use crate::properties::field_edit::{FieldEdit, edited_part};
use rspice_design_model::Point;

/// `part` with each field's text typed.
fn typed(part: &Component, sheet: Option<&PropertySheet>, fields: &[(&str, &str)]) -> Component {
    let edits: Vec<FieldEdit> = fields
        .iter()
        .map(|(field, text)| FieldEdit::new(*field, *text))
        .collect();
    edited_part(part, sheet, &edits, Default::default()).expect("the fields take it")
}

#[test]
fn module_parameters_cannot_replace_instance_identity_or_legacy_labels() {
    let mut part =
        Component::new(2, ComponentType::CellInstance, Point::origin()).with_name_value("X1", "77");
    part.params = "name=device symbol=alt".to_owned();
    let values = collect_properties_with_sheet(&part, None);
    assert!(
        !values.contains_key("value"),
        "a legacy caption never becomes an override"
    );
    let part = typed(&part, None, &[("value", "2k")]);
    assert_eq!(part.name, "X1");
    assert_eq!(part.value, "77");
    assert_eq!(part.params, "name=device symbol=alt value=2k");
}

#[test]
fn numeric_serialization_is_shortest_and_round_trips_exactly() {
    let values = [
        1.234_567_890_123_456_7,
        1.234_567_890_123_456_7e-27,
        f64::from_bits(1),
        f64::MAX,
    ];

    for value in values {
        let serialized = property_value_to_string(&PropertyValue::number(value));
        let parsed = rspice_vocabulary::quantity::parse_engineering_value(&serialized)
            .unwrap_or_else(|error| panic!("{serialized:?} is not a decimal: {error}"));
        assert_eq!(
            parsed.to_bits(),
            value.to_bits(),
            "serialization changed {value:?} to {parsed:?}"
        );
    }
}

/// A transistor's value is its model's name: the form reads it as the text
/// it is, not as an expression in braces, and writes it back unchanged.
#[test]
fn a_model_held_as_the_value_reads_as_text() {
    let registry = PropertyCatalog::new();
    let mut component = Component::new(1, ComponentType::Nmos, Point::origin());
    component.value = "nch".to_owned();
    let sheet = registry.get(component.kind);

    let properties = collect_properties_with_sheet(&component, sheet);
    assert_eq!(
        properties.get("model"),
        Some(&PropertyValue::String("nch".to_owned()))
    );
}

/// An imported ground keeps the glyph of the tool it came from through any
/// edit that leaves its skin alone. Choosing a skin replaces that glyph, so
/// choosing the default afterwards draws RSpice's own ground.
#[test]
fn a_chosen_skin_replaces_an_imported_grounds_glyph() {
    use crate::schematic::ground_glyph::GroundGlyph;

    let registry = PropertyCatalog::new();
    let mut ground = Component::new(1, ComponentType::Ground, Point::origin());
    ground.ground_glyph = GroundGlyph::Qspice;
    let sheet = registry.get(ground.kind);
    let choose = |ground: &mut Component, skin: &str| {
        *ground = typed(ground, sheet, &[("symbol", skin)]);
    };

    ground = typed(&ground, sheet, &[("name", "0")]);
    assert_eq!(ground.ground_glyph, GroundGlyph::Qspice);
    choose(&mut ground, "default");
    assert_eq!(ground.ground_glyph, GroundGlyph::Qspice);

    choose(&mut ground, "earth");
    assert_eq!(
        (ground.symbol_variant.as_deref(), ground.ground_glyph),
        (Some("earth"), GroundGlyph::Native)
    );
    choose(&mut ground, "default");
    assert_eq!(
        (ground.symbol_variant.as_deref(), ground.ground_glyph),
        (None, GroundGlyph::Native)
    );
}

/// The field a part keeps as its value, and the fields beside it.
#[test]
fn a_part_s_leading_field_is_its_value() {
    let registry = PropertyCatalog::new();
    for (kind, held, field, text, value, params) in [
        (ComponentType::VoltageSourceAc, "1", "ac", "2.5", "2.5", ""),
        (ComponentType::CurrentSourceAc, "1", "ac", "2.5", "2.5", ""),
        (ComponentType::Nmos, "nch", "w", "2u", "nch", "w=2u"),
        (ComponentType::Pmos, "pch", "w", "2u", "pch", "w=2u"),
        (ComponentType::Nmos, "nch", "m", "4", "nch", "m=4"),
        (ComponentType::OpAmp, "100000", "gain", "250k", "250k", ""),
        (ComponentType::VoltageSource, "5", "rp", "", "5", ""),
        (ComponentType::Resistor, "1k", "tc1", "0", "1k", "tc1=0"),
    ] {
        let part = Component::new(1, kind, Point::origin()).with_name_value("U1", held);
        let part = typed(&part, registry.get(kind), &[(field, text)]);
        assert_eq!((part.value.as_str(), part.params.as_str()), (value, params));
        assert!(part.multiplicity.is_none());
    }
}

#[test]
fn legacy_port_contract_is_materialized_without_losing_extension_metadata() {
    let registry = PropertyCatalog::new();
    let mut component =
        Component::new(7, ComponentType::Port, Point::origin()).with_name_value("", "BIAS_EN");
    component.params = "dir=input vendor_role=calibration".to_owned();

    let properties = collect_properties_with_sheet(&component, registry.get(component.kind));

    assert_eq!(
        properties.get("value"),
        Some(&PropertyValue::String("BIAS_EN".to_owned()))
    );
    assert!(matches!(
        properties.get("dir"),
        Some(PropertyValue::Enum { selected, .. }) if selected == "in"
    ));
    assert!(matches!(
        properties.get("signal_type"),
        Some(PropertyValue::Enum { selected, .. }) if selected == "analog"
    ));
    assert!(matches!(
        properties.get("discipline"),
        Some(PropertyValue::Enum { selected, .. }) if selected == "electrical"
    ));
    assert!(matches!(
        properties.get("documentation"),
        Some(PropertyValue::String(value)) if !value.is_empty()
    ));

    let component = typed(
        &component,
        registry.get(component.kind),
        &[("documentation", "Enables the bias")],
    );
    let encoded = parse_params_string(&component.params);
    assert_eq!(
        component.port_contract().map(|contract| contract.direction),
        Some(crate::schematic::port::PortDirection::In)
    );
    assert_eq!(
        encoded.get("documentation").map(String::as_str),
        Some("Enables the bias")
    );
    assert_eq!(
        encoded.get("signal_type").map(String::as_str),
        Some("analog")
    );
    assert_eq!(
        encoded.get("discipline").map(String::as_str),
        Some("electrical")
    );
    assert_eq!(
        encoded.get("vendor_role").map(String::as_str),
        Some("calibration")
    );
}

#[test]
fn cell_instance_multiplicity_round_trips_through_the_typed_field() {
    let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
    component.params = "wp=2u".to_owned();
    assert_eq!(
        collect_properties_with_sheet(&component, None).get("m"),
        Some(&PropertyValue::number(1.0)),
        "an instance standing for itself reads as one, not as nothing"
    );

    let four = typed(&component, None, &[("m", "4")]);
    assert_eq!(
        four.multiplicity.map(InstanceMultiplicity::value),
        Some(4.0)
    );
    assert_eq!(four.params, "wp=2u", "m never lands in the parameter text");
    assert!(typed(&four, None, &[("m", "1")]).multiplicity.is_none());
    assert!(
        edited_part(
            &four,
            None,
            &[FieldEdit::new("m", "-2")],
            Default::default()
        )
        .is_err()
    );
}

/// A functional part's sheet spells its settings in capitals, and parameter
/// text reads in any case: the dialog opens on the instance's own values, and
/// committing it unchanged keeps each value once.
#[test]
fn a_cell_instance_reads_its_settings_whatever_case_the_sheet_spells_them_in() {
    use crate::properties::{PropertyDefinition, PropertyType};
    let choices = |options: &[&str]| -> Vec<String> {
        options.iter().map(|option| (*option).to_owned()).collect()
    };
    let mut sheet = PropertySheet::new();
    sheet.add(
        PropertyDefinition::new("INPUTS")
            .with_type(PropertyType::Enum)
            .with_default(PropertyValue::enumeration(
                "2",
                choices(&["2", "3", "4", "5"]),
            )),
    );
    sheet.add(
        PropertyDefinition::new("OUTPUT")
            .with_type(PropertyType::Enum)
            .with_default(PropertyValue::enumeration(
                "Push-pull",
                choices(&["Push-pull", "Open drain", "Open source"]),
            )),
    );
    sheet.add(
        PropertyDefinition::new("VHIGH")
            .with_type(PropertyType::Expression)
            .with_default(PropertyValue::expression("5")),
    );
    let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
    component.params = "INPUTS=3 output=\"Open drain\" Vhigh=3.3".to_owned();

    let properties = collect_properties_with_sheet(&component, Some(&sheet));
    assert!(matches!(
        properties.get("INPUTS"),
        Some(PropertyValue::Enum { selected, .. }) if selected == "3"
    ));
    assert!(matches!(
        properties.get("OUTPUT"),
        Some(PropertyValue::Enum { selected, .. }) if selected == "Open drain"
    ));
    assert_eq!(
        properties.get("VHIGH"),
        Some(&PropertyValue::expression("3.3"))
    );
    for lower in ["inputs", "output", "vhigh"] {
        assert!(!properties.contains_key(lower), "{lower} read twice");
    }

    let component = typed(&component, Some(&sheet), &[("vhigh", "1.8")]);
    assert_eq!(component.params, "INPUTS=3 output=\"Open drain\" VHIGH=1.8");
}

/// R, C and L carry the tolerance pair, and the resistor its two
/// parasitics.
#[test]
fn sheets_carry_tolerance_and_parasitic_rows_where_they_apply() {
    let registry = PropertyCatalog::new();
    for kind in [
        ComponentType::Resistor,
        ComponentType::Capacitor,
        ComponentType::Inductor,
    ] {
        let sheet = registry.get(kind).expect("sheet");
        assert!(sheet.get("tol").is_some() && sheet.get("tol_dist").is_some());
    }
    let resistor = registry.get(ComponentType::Resistor).expect("sheet");
    assert!(resistor.get("cpar").is_some() && resistor.get("lser").is_some());
}

/// A drawing saved while every part had a value field opens without the values
/// that no field shows. The voltage a port ran with is in its DC voltage
/// field, and a switch's model in its Model field. A value that names a net
/// or a cell stays.
#[test]
fn a_loaded_drawing_keeps_no_value_without_a_field() {
    use crate::schematic::document::SchematicDocument;
    use crate::schematic::owned::Schematic;
    use ComponentType as Kind;
    let cases = [
        (Kind::TransmissionLine, "75", "z0=50", "", "z0=50"),
        (Kind::RfPort, "2", "port=1", "", "port=1 dc=2"),
        (Kind::RfPort, "{vb + 1}", "", "", "dc={vb + 1}"),
        (Kind::RfPort, "2", "dc=3", "", "dc=3"),
        (Kind::VSwitch, "SMOD", "", "", "model=SMOD"),
        (Kind::VSwitch, "Ron=1 Vt=2", "", "Ron=1 Vt=2", ""),
        (Kind::VSwitch, "7", "model=SMOD", "", "model=SMOD"),
        (Kind::Resistor, "1k", "", "1k", ""),
        (Kind::Diode, "D1N4148", "", "D1N4148", ""),
        (Kind::Ground, "vss", "", "vss", ""),
        (Kind::CellInstance, "amp", "", "amp", ""),
    ];
    for (kind, value, params, left, held) in cases {
        let mut part = Component::new(1, kind, Point::origin()).with_name_value("X1", value);
        part.params = params.to_owned();
        let drawing = Schematic::from_document(SchematicDocument {
            components: vec![part],
            ..Default::default()
        });
        let stored = serde_json::to_string(&drawing).expect("stores");
        let loaded: Schematic = serde_json::from_str(&stored).expect("loads");
        let part = &loaded.document().components[0];
        assert_eq!(
            (part.value.as_str(), part.params.as_str()),
            (left, held),
            "{kind:?} {value} {params}"
        );
    }
}
