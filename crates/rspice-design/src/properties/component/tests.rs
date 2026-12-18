//! Component property mapping scenarios.

use super::*;
use crate::properties::PropertyCatalog;
use rspice_design_model::Point;

#[test]
fn renaming_a_resistor_preserves_zero_until_its_override_is_cleared() {
    let registry = PropertyCatalog::new();
    let mut part =
        Component::new(1, ComponentType::Resistor, Point::origin()).with_name_value("R1", "1k");
    let sheet = registry.get(part.kind);
    part.params = "model=RM tc1=0".to_owned();
    let mut values = collect_properties_with_sheet(&part, sheet);
    values.insert("name".into(), PropertyValue::string("R2"));
    apply_properties_with_sheet(&mut part, &values, sheet).unwrap();
    assert_eq!(part.name, "R2");
    assert_eq!(
        parse_params_string(&part.params),
        parse_params_string("model=RM tc1=0")
    );
    values.insert("tc1".into(), PropertyValue::expression(""));
    apply_properties_with_sheet(&mut part, &values, sheet).unwrap();
    assert_eq!(part.params, "model=RM");
    values.insert("tc1".into(), PropertyValue::number(0.0));
    apply_properties_with_sheet(&mut part, &values, sheet).unwrap();
    assert_eq!(parse_params_string(&part.params)["tc1"], "0");
}

#[test]
fn module_parameters_cannot_replace_instance_identity_or_legacy_labels() {
    let mut part =
        Component::new(2, ComponentType::CellInstance, Point::origin()).with_name_value("X1", "77");
    part.params = "name=device symbol=alt".to_owned();
    let mut values = collect_properties_with_sheet(&part, None);
    assert!(
        !values.contains_key("value"),
        "a legacy caption never becomes an override"
    );
    values.insert("value".into(), PropertyValue::number(2000.0));
    apply_properties_with_sheet(&mut part, &values, None).unwrap();
    assert_eq!(part.name, "X1");
    assert_eq!(part.value, "77");
    assert_eq!(
        parse_params_string(&part.params),
        parse_params_string("name=device symbol=alt value=2000")
    );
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
        let parsed = serialized
            .parse::<f64>()
            .unwrap_or_else(|error| panic!("{serialized:?} is not a decimal: {error}"));
        assert_eq!(
            parsed.to_bits(),
            value.to_bits(),
            "serialization changed {value:?} to {parsed:?}"
        );
    }
}

#[test]
fn component_bridge_preserves_high_precision_primary_values() {
    let registry = PropertyCatalog::new();
    let value = 1.234_567_890_123_456_7e-6;
    let mut component = Component::new(1, ComponentType::Resistor, Point::origin());
    let properties = HashMap::from([("r".to_owned(), PropertyValue::number(value))]);

    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();

    assert_eq!(
        component
            .value
            .parse::<f64>()
            .expect("serialized resistance"),
        value
    );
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
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();
    assert_eq!(component.value, "nch");
}

#[test]
fn component_bridge_persists_the_normalized_reference_identity() {
    let registry = PropertyCatalog::new();
    let mut component = Component::new(1, ComponentType::Resistor, Point::origin());
    let properties = HashMap::from([(
        "name".to_owned(),
        PropertyValue::String("  R42  ".to_owned()),
    )]);

    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();

    assert_eq!(component.name, "R42");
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
        let mut properties = collect_properties_with_sheet(ground, sheet);
        properties.insert(
            "symbol".to_owned(),
            PropertyValue::Enum {
                selected: skin.to_owned(),
                options: vec![
                    "default".to_owned(),
                    "earth".to_owned(),
                    "chassis".to_owned(),
                ],
            },
        );
        apply_properties_with_sheet(ground, &properties, sheet).unwrap();
    };

    let unchanged = collect_properties_with_sheet(&ground, sheet);
    apply_properties_with_sheet(&mut ground, &unchanged, sheet).unwrap();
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

#[test]
fn component_bridge_does_not_drop_a_small_nonzero_default_delta() {
    let registry = PropertyCatalog::new();
    let value = 5.0e-16;
    let mut component = Component::new(1, ComponentType::Resistor, Point::origin());
    let properties = HashMap::from([("tc1".to_owned(), PropertyValue::number(value))]);

    assert!(!property_values_equal(
        &PropertyValue::number(value),
        &PropertyValue::number(0.0)
    ));
    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();

    let serialized = parse_params_string(&component.params);
    let tc1 = serialized.get("tc1").expect("non-default tc1 is retained");
    assert_eq!(tc1.parse::<f64>().expect("serialized tc1"), value);
}

#[test]
fn ac_source_magnitude_updates_the_emitted_primary_value() {
    let registry = PropertyCatalog::new();
    for kind in [
        ComponentType::VoltageSourceAc,
        ComponentType::CurrentSourceAc,
    ] {
        let mut component = Component::new(1, kind, Point::origin()).with_name_value("SRC1", "1");
        let mut properties =
            collect_properties_with_sheet(&component, registry.get(component.kind));
        properties.insert("ac".to_owned(), PropertyValue::number(2.5));

        let sheet = registry.get(component.kind);
        apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();

        assert_eq!(component.value, "2.5");
        assert!(!parse_params_string(&component.params).contains_key("ac"));
    }
}

#[test]
fn mos_width_never_replaces_the_model_binding() {
    let registry = PropertyCatalog::new();
    for kind in [ComponentType::Nmos, ComponentType::Pmos] {
        let mut component =
            Component::new(1, kind, Point::origin()).with_name_value("M1", "core_model");
        let mut properties =
            collect_properties_with_sheet(&component, registry.get(component.kind));
        properties.insert("w".to_owned(), PropertyValue::number(2e-6));

        let sheet = registry.get(component.kind);
        apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();

        assert_eq!(component.value, "core_model");
        assert_eq!(
            parse_params_string(&component.params)
                .get("w")
                .map(String::as_str),
            Some("0.000002")
        );
    }
}

#[test]
fn op_amp_gain_is_the_positional_primary_value() {
    let registry = PropertyCatalog::new();
    let mut component =
        Component::new(1, ComponentType::OpAmp, Point::origin()).with_name_value("E1", "100000");
    let mut properties = collect_properties_with_sheet(&component, registry.get(component.kind));
    properties.insert("gain".to_owned(), PropertyValue::number(250000.0));

    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();

    assert_eq!(component.value, "250000");
    assert!(!parse_params_string(&component.params).contains_key("gain"));
}

#[test]
fn blank_optional_source_defaults_are_omitted_from_durable_parameters() {
    let registry = PropertyCatalog::new();
    let mut component = Component::new(1, ComponentType::VoltageSource, Point::origin());
    let properties = HashMap::from([("rp".to_owned(), PropertyValue::Expression(String::new()))]);

    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();

    assert!(component.params.is_empty());
    assert!(!component.params.contains("inf"));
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

    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();
    let encoded = parse_params_string(&component.params);
    assert_eq!(encoded.get("dir").map(String::as_str), Some("in"));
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
    let registry = PropertyCatalog::new();
    let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
    component.params = "wp=2u".to_owned();

    let mut properties = collect_properties_with_sheet(&component, registry.get(component.kind));
    assert_eq!(
        properties.get(InstanceMultiplicity::PARAMETER_NAME),
        Some(&PropertyValue::number(1.0)),
        "an instance standing for itself reads as one, not as nothing"
    );

    properties.insert(
        InstanceMultiplicity::PARAMETER_NAME.to_owned(),
        PropertyValue::number(4.0),
    );
    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();
    assert_eq!(
        component.multiplicity.map(InstanceMultiplicity::value),
        Some(4.0)
    );
    let params = parse_params_string(&component.params);
    assert!(
        !params.contains_key(InstanceMultiplicity::PARAMETER_NAME),
        "the reserved multiplier must never land in parameter text: {}",
        component.params
    );
    assert_eq!(params.get("wp").map(String::as_str), Some("2u"));

    properties.insert(
        InstanceMultiplicity::PARAMETER_NAME.to_owned(),
        PropertyValue::number(1.0),
    );
    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();
    assert!(component.multiplicity.is_none());

    properties.insert(
        InstanceMultiplicity::PARAMETER_NAME.to_owned(),
        PropertyValue::number(-2.0),
    );
    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();
    assert!(
        component.multiplicity.is_none(),
        "a value the engine refuses is not stored on the instance"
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

    apply_properties_with_sheet(&mut component, &properties, Some(&sheet)).unwrap();
    let params = parse_params_string(&component.params);
    assert_eq!(params.len(), 3, "{}", component.params);
    assert_eq!(params.get("inputs").map(String::as_str), Some("3"));
    assert_eq!(params.get("output").map(String::as_str), Some("Open drain"));
    assert_eq!(params.get("vhigh").map(String::as_str), Some("3.3"));
}

#[test]
fn a_primitive_keeps_its_own_m_parameter_in_parameter_text() {
    let registry = PropertyCatalog::new();
    let mut component = Component::new(1, ComponentType::Nmos, Point::origin());
    let properties = HashMap::from([(
        InstanceMultiplicity::PARAMETER_NAME.to_owned(),
        PropertyValue::number(4.0),
    )]);

    let sheet = registry.get(component.kind);
    apply_properties_with_sheet(&mut component, &properties, sheet).unwrap();

    assert!(component.multiplicity.is_none());
    assert_eq!(
        parse_params_string(&component.params)
            .get(InstanceMultiplicity::PARAMETER_NAME)
            .map(String::as_str),
        Some("4"),
        "on a device card `m` is an ordinary device parameter"
    );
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
