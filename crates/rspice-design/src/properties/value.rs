//! Schema-aware quantity and expression parsing, independent of editor state.

use crate::properties::{PropertyDefinition, PropertyValue};
use rspice_vocabulary::quantity::{
    QuantityInputKind, QuantityPresentationPolicy, UiNumberLocale, parse_ui_quantity,
};

pub fn parse_number_source(
    def: &PropertyDefinition,
    text: &str,
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
) -> Result<PropertyValue, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || has_incomplete_exponent(trimmed) {
        return Err(format!("{} needs a complete number", def.display_name));
    }
    parse_expression_source(def, trimmed, quantity_policy, number_locale)
}

/// `text` as the quantity reader takes it in a field whose well states the
/// field's unit after the value: a bare number is an angle or a temperature
/// in that unit, which the reader refuses without one written. A time or a
/// frequency is left to the reader's input preference.
fn in_stated_unit<'a>(def: &PropertyDefinition, text: &'a str) -> std::borrow::Cow<'a, str> {
    let trimmed = text.trim();
    match def.unit.as_deref() {
        // In a tesla field, the trailing T names the unit. Parse any
        // preceding prefix normally. Expressions still use the original text.
        Some("T") => std::borrow::Cow::Borrowed(trimmed.strip_suffix('T').unwrap_or(trimmed)),
        Some(unit)
            if matches!(
                property_quantity_kind(def),
                QuantityInputKind::Angle
                    | QuantityInputKind::Temperature
                    | QuantityInputKind::TemperatureDelta
            ) && trimmed.parse::<f64>().is_ok() =>
        {
            std::borrow::Cow::Owned(format!("{trimmed}{unit}"))
        }
        _ => std::borrow::Cow::Borrowed(text),
    }
}

fn has_incomplete_exponent(source: &str) -> bool {
    let Some(index) = source.rfind(['e', 'E']) else {
        return false;
    };
    let (coefficient, exponent) = source.split_at(index);
    coefficient.parse::<f64>().is_ok() && matches!(exponent, "e" | "E" | "e+" | "E+" | "e-" | "E-")
}

/// Parse an expression-capable property without allowing numeric constants to
/// evade the property's quantity policy or numeric range. A source that can be
/// evaluated without parameters is a constant quantity; a source with an
/// unresolved parameter remains a symbolic SPICE expression.
pub fn parse_expression_source(
    def: &PropertyDefinition,
    text: &str,
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
) -> Result<PropertyValue, String> {
    // User input follows the declaration's language. Saved parameters and
    // the expression evaluator always use SPICE spellings.
    let normalized;
    let text = if def.verilog_numbers {
        normalized = rspice_vocabulary::property::deck_number_spelling(text);
        &normalized
    } else {
        text
    };
    let quantity_error = match parse_ui_quantity(
        &in_stated_unit(def, text),
        property_quantity_kind(def),
        quantity_policy,
        number_locale,
    ) {
        Ok(value) => {
            let value = PropertyValue::number(value_for_property_schema(def, value));
            def.validate(&value)?;
            return Ok(value);
        }
        Err(error) => error,
    };

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return if def.required {
            Err(format!("{} expression is empty", def.display_name))
        } else {
            Ok(PropertyValue::Expression(String::new()))
        };
    }
    let expression = trimmed
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
        .unwrap_or(trimmed)
        .trim();
    let parsed = rspice_core_netlist::netlist::expr::parse_expression(expression)
        .map_err(|error| format!("{} expression: {error}", def.display_name))?;

    // Successful evaluation with an empty parameter context proves this is a
    // constant, not a symbolic parameter expression. It must therefore obey
    // the same explicit-unit policy as any other literal quantity.
    match rspice_core_netlist::netlist::expr::evaluate(
        &parsed,
        &rspice_core_netlist::netlist::expr::ParamContext::new(),
    ) {
        Ok(constant) => {
            if property_quantity_kind(def) == QuantityInputKind::EngineeringScalar {
                if !constant.is_finite() {
                    return Err(format!("{} must be finite", def.display_name));
                }
                let value = PropertyValue::number(constant);
                def.validate(&value)?;
                return Ok(value);
            }
            return Err(quantity_error.to_string());
        }
        Err(rspice_core_netlist::netlist::expr::ExprError::UndefinedParam(_)) => {}
        Err(error) => return Err(format!("{} expression: {error}", def.display_name)),
    }

    Ok(PropertyValue::Expression(expression.to_owned()))
}

pub fn property_quantity_kind(def: &PropertyDefinition) -> QuantityInputKind {
    match def.unit.as_deref() {
        Some("s") => QuantityInputKind::Time,
        Some("Hz") => QuantityInputKind::Frequency,
        Some("°" | "deg" | "rad") => QuantityInputKind::Angle,
        Some("K" | "°F") => QuantityInputKind::Temperature,
        Some("°C") if def.name.eq_ignore_ascii_case("temp") => QuantityInputKind::Temperature,
        Some("°C") => QuantityInputKind::TemperatureDelta,
        _ => QuantityInputKind::EngineeringScalar,
    }
}

/// Registry numeric values retain the unit declared by their schema. The
/// unit-safe parser returns SI, so only legacy degree/Celsius schemas need a
/// boundary conversion before the property bridge writes them.
fn value_for_property_schema(def: &PropertyDefinition, value_si: f64) -> f64 {
    match def.unit.as_deref() {
        Some("°" | "deg") => value_si.to_degrees(),
        Some("°C") if def.name.eq_ignore_ascii_case("temp") => value_si - 273.15,
        Some("°F") => (value_si - 273.15) * 1.8 + 32.0,
        _ => value_si,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::properties::PropertyType;

    #[test]
    fn saturation_field_accepts_tesla_without_treating_it_as_tera() {
        let ms = crate::properties::PropertyCatalog::shared()
            .get(crate::schematic::component_type::ComponentType::SaturableInductor)
            .and_then(|sheet| sheet.get("ms"))
            .unwrap();
        let read = |def: &PropertyDefinition, text: &str| {
            parse_number_source(def, text, Default::default(), Default::default()).unwrap()
        };
        for text in ["0.4", "0.4T", "0.4 T", "400mT"] {
            assert_eq!(read(ms, text), PropertyValue::number(0.4));
        }
        let locale = UiNumberLocale {
            decimal_separator: Some(','),
        };
        assert_eq!(
            parse_number_source(ms, "0,4T", Default::default(), locale),
            Ok(PropertyValue::number(0.4))
        );
        assert_eq!(read(ms, "satT"), PropertyValue::expression("satT"));
        assert_eq!(read(ms, "{0.4T}"), PropertyValue::number(4e11));
        let resistance = PropertyDefinition::new("r").with_unit("Ω");
        assert_eq!(read(&resistance, "0.4T"), PropertyValue::number(4e11));
    }

    #[test]
    fn literal_and_expression_scales_follow_the_parameter_language() {
        let spice = PropertyDefinition::new("gain").with_type(PropertyType::Number);
        let va = spice.clone().with_verilog_numbers();
        let read = |def: &PropertyDefinition, text: &str| {
            parse_number_source(def, text, Default::default(), Default::default()).unwrap()
        };
        assert_eq!(read(&spice, "10M"), PropertyValue::number(0.01));
        assert_eq!(read(&va, "10m"), PropertyValue::number(0.01));
        assert_eq!(read(&va, "10M"), PropertyValue::number(1e7));
        assert_eq!(
            parse_number_source(
                &va,
                "1,5M",
                Default::default(),
                UiNumberLocale {
                    decimal_separator: Some(',')
                }
            )
            .unwrap(),
            PropertyValue::number(1.5e6)
        );
        assert_eq!(
            read(&va.clone().with_unit("Hz"), "1.5 MHz"),
            PropertyValue::number(1.5e6)
        );
        assert_eq!(read(&va, "{10M * 2}"), PropertyValue::number(2e7));
        assert_eq!(
            read(&va, "{gain1M * 10M}"),
            PropertyValue::expression("gain1M * 10Meg")
        );
    }

    #[test]
    fn registry_units_select_safe_interactive_quantity_kinds() {
        let time = PropertyDefinition::new("td").with_unit("s");
        let frequency = PropertyDefinition::new("freq").with_unit("Hz");
        let phase = PropertyDefinition::new("phase").with_unit("°");
        let delta_temperature = PropertyDefinition::new("dtemp").with_unit("°C");
        assert_eq!(property_quantity_kind(&time), QuantityInputKind::Time);
        assert_eq!(
            property_quantity_kind(&frequency),
            QuantityInputKind::Frequency
        );
        assert_eq!(property_quantity_kind(&phase), QuantityInputKind::Angle);
        assert_eq!(
            property_quantity_kind(&delta_temperature),
            QuantityInputKind::TemperatureDelta
        );
        assert_eq!(
            value_for_property_schema(&phase, std::f64::consts::FRAC_PI_2),
            90.0
        );
    }

    /// A typed field and the reader of a stored value read every prefix and
    /// unit spelling as the engine's deck lexer does. They keep their own copy
    /// of the engine's suffix table, because their crate cannot depend on the
    /// engine; this is what keeps that copy honest. The reader of stored values
    /// and SPICE spelling must read every prefix the engine knows; under strict
    /// spelling a field may refuse a spelling, but never read one as another
    /// value.
    #[test]
    fn typed_fields_read_every_prefix_and_unit_the_way_the_engine_does() {
        use rspice_core_netlist::netlist::lexer::spice_suffix_scale;
        use rspice_vocabulary::quantity::{EngineeringSuffixPolicy, parse_engineering_value};

        let locale = UiNumberLocale::default();
        let prefixes = [
            "", "T", "t", "G", "g", "Meg", "MEG", "meg", "M", "m", "k", "K", "u", "U", "n", "N",
            "p", "P", "f", "F", "mil", "MIL", "X", "x", "a", "A", "\u{b5}", "\u{3bc}",
        ];
        let units = ["", "Hz", "hz", "HZ", "s", "V", "A", "F", "H", "Ohm"];
        for prefix in prefixes {
            for unit in units {
                let suffix = format!("{prefix}{unit}");
                assert_eq!(
                    parse_engineering_value(&format!("2{suffix}")),
                    Ok(2.0 * spice_suffix_scale(&suffix).0),
                    "2{suffix} as a stored value"
                );
            }
        }
        for suffixes in [
            EngineeringSuffixPolicy::StrictRspice,
            EngineeringSuffixPolicy::ClassicSpiceCompatibility,
        ] {
            let policy = QuantityPresentationPolicy {
                engineering_suffixes: suffixes,
                ..QuantityPresentationPolicy::default()
            };
            for prefix in prefixes {
                for unit in units {
                    let suffix = format!("{prefix}{unit}");
                    let text = format!("2{suffix}");
                    let kinds: &[QuantityInputKind] = match unit {
                        "Hz" => &[
                            QuantityInputKind::Frequency,
                            QuantityInputKind::EngineeringScalar,
                        ],
                        "s" => &[
                            QuantityInputKind::Time,
                            QuantityInputKind::EngineeringScalar,
                        ],
                        _ => &[QuantityInputKind::EngineeringScalar],
                    };
                    for &kind in kinds {
                        let Ok(read) = parse_ui_quantity(&text, kind, policy, locale) else {
                            continue;
                        };
                        let engine = 2.0 * spice_suffix_scale(&suffix).0;
                        assert_eq!(read, engine, "{text} as {kind:?} under {suffixes:?}");
                    }
                }
            }
        }

        let spice = QuantityPresentationPolicy {
            engineering_suffixes: EngineeringSuffixPolicy::ClassicSpiceCompatibility,
            ..QuantityPresentationPolicy::default()
        };
        for prefix in [
            "T", "t", "G", "g", "Meg", "MEG", "meg", "M", "m", "k", "K", "u", "U", "n", "N", "p",
            "P", "f", "F", "mil", "MIL",
        ] {
            for (unit, kind) in [
                ("", QuantityInputKind::EngineeringScalar),
                ("s", QuantityInputKind::Time),
                ("Hz", QuantityInputKind::Frequency),
            ] {
                let text = format!("2{prefix}{unit}");
                assert!(
                    parse_ui_quantity(&text, kind, spice, locale).is_ok(),
                    "SPICE spelling must read {text} as {kind:?}"
                );
            }
        }
        assert_eq!(
            parse_ui_quantity("10MHz", QuantityInputKind::Frequency, spice, locale),
            Ok(10e6)
        );
    }

    #[test]
    fn numeric_source_parser_distinguishes_quantities_expressions_and_incomplete_text() {
        let definition = PropertyDefinition::new("gain").with_type(PropertyType::Number);
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();

        assert_eq!(
            parse_number_source(&definition, "10k", policy, locale),
            Ok(PropertyValue::number(10_000.0))
        );
        assert_eq!(
            parse_number_source(&definition, "gain", policy, locale),
            Ok(PropertyValue::Expression("gain".to_owned()))
        );
        assert_eq!(
            parse_number_source(&definition, "{gain * 2}", policy, locale),
            Ok(PropertyValue::Expression("gain * 2".to_owned()))
        );
        assert!(parse_number_source(&definition, "1e", policy, locale).is_err());
        assert!(parse_number_source(&definition, "", policy, locale).is_err());
        assert!(parse_number_source(&definition, "{", policy, locale).is_err());
    }

    #[test]
    fn numeric_source_parser_live_validates_ranges_and_constant_errors() {
        let definition = PropertyDefinition::new("gain")
            .with_display_name("Gain")
            .with_type(PropertyType::Number)
            .with_range(0.0, 10.0);
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();

        assert!(parse_number_source(&definition, "11", policy, locale).is_err());
        assert!(parse_number_source(&definition, "6 * 2", policy, locale).is_err());
        assert!(parse_number_source(&definition, "1 / 0", policy, locale).is_err());
        assert_eq!(
            parse_number_source(&definition, "gain_parameter", policy, locale),
            Ok(PropertyValue::Expression("gain_parameter".to_owned()))
        );
    }

    #[test]
    fn expression_parser_enforces_real_registry_phase_units_and_range() {
        let registry = crate::properties::PropertyCatalog::new();
        let phase = registry
            .get(crate::schematic::component_type::ComponentType::VoltageSource)
            .and_then(|sheet| sheet.get("acphase"))
            .expect("voltage-source AC phase definition");
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();

        assert!(parse_expression_source(phase, "400", policy, locale).is_err());
        assert!(parse_expression_source(phase, "2 * 200", policy, locale).is_err());
        assert!(parse_expression_source(phase, "400 deg", policy, locale).is_err());

        let parsed = parse_expression_source(phase, "90 deg", policy, locale)
            .expect("explicit in-range phase");
        assert_eq!(parsed.as_number(), Some(90.0));
        assert_eq!(
            parse_expression_source(phase, "phase_parameter", policy, locale),
            Ok(PropertyValue::Expression("phase_parameter".to_owned()))
        );
    }

    #[test]
    fn scalar_constant_expressions_are_evaluated_and_range_checked() {
        let definition = PropertyDefinition::new("gain")
            .with_display_name("Gain")
            .with_type(PropertyType::Expression)
            .with_range(0.0, 10.0);
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();

        assert_eq!(
            parse_expression_source(&definition, "4 * 2", policy, locale),
            Ok(PropertyValue::number(8.0))
        );
        assert!(parse_expression_source(&definition, "4 * 3", policy, locale).is_err());
    }

    #[test]
    fn expression_evaluation_errors_are_not_misclassified_as_symbolic() {
        let definition = PropertyDefinition::new("gain")
            .with_display_name("Gain")
            .with_type(PropertyType::Expression);
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();

        let division = parse_expression_source(&definition, "1 / 0", policy, locale)
            .expect_err("division by zero is invalid");
        assert!(division.contains("Division by zero"));

        let unknown = parse_expression_source(&definition, "unknown_function(1)", policy, locale)
            .expect_err("unknown function is invalid");
        assert!(unknown.contains("Unknown function"));
    }
}
