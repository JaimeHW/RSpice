//! Component property mapping scenarios.

use super::*;
use crate::properties::PropertyCatalog;
use rspice_design_model::Point;

#[test]
fn new_pwl_sources_seed_the_registry_waveform_default() {
    let registry = PropertyCatalog::new();

    for (kind, expected) in [
        (ComponentType::VoltageSourcePwl, "0 0 1u 1 2u 0"),
        (ComponentType::CurrentSourcePwl, "0 0 1u 1m 2u 0"),
    ] {
        let component = Component::new(1, kind, Point::origin());
        let properties = collect_properties_with_sheet(&component, registry.get(component.kind));

        assert_eq!(
            properties.get("pwl_data"),
            Some(&PropertyValue::String(expected.to_owned()))
        );
    }
}

#[test]
fn authored_pwl_source_uses_the_schema_string_type() {
    let registry = PropertyCatalog::new();
    let component = Component::new(1, ComponentType::VoltageSourcePwl, Point::origin())
        .with_name_value("V1", "0 0 2n 1");

    let properties = collect_properties_with_sheet(&component, registry.get(component.kind));

    assert_eq!(
        properties.get("pwl_data"),
        Some(&PropertyValue::String("0 0 2n 1".to_owned()))
    );
}

/// A number-typed field authored with its unit is a number, not an
/// expression. `1ms` used to reach the sheet as `Expression("1ms")` —
/// the notation parser refused the `s` — so a width typed in the form
/// every deck uses stopped being a quantity the moment it was written.
#[test]
fn a_number_field_authored_with_its_unit_stays_a_number() {
    let registry = PropertyCatalog::new();
    let parsed = property_value_from_schema(
        "pw",
        "1ms".to_owned(),
        registry.get(ComponentType::VoltageSourcePulse),
    );

    assert_eq!(parsed.as_number(), Some(1e-3));
}
