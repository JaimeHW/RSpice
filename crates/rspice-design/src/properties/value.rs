//! Schema-aware quantity and expression parsing, independent of editor state.

use crate::properties::{PropertyDefinition, PropertyValue};
use rspice_core_netlist::netlist::expr::{
    Expr, ExprError, ParamContext, UnaryOpKind, evaluate, parse_expression,
};
use rspice_core_netlist::netlist::lexer::parse_spice_value_complete;
use rspice_vocabulary::property::deck_number_spelling;
use rspice_vocabulary::quantity::{
    QuantityInputError, QuantityInputKind, QuantityPresentationPolicy, StatedUnit, UiNumberLocale,
    exact_engineering_value,
};

/// What the text of a number field says.
#[derive(Debug, Clone, PartialEq)]
pub enum NumberSource {
    /// Nothing: the field's default applies.
    Empty,
    /// A number, in the unit the field states.
    Quantity(f64),
    /// A formula. `value` is its result where it names no parameter or
    /// function of the netlist's own.
    Formula {
        source: String,
        braced: bool,
        value: Option<f64>,
    },
}

/// Read what is typed in the number field `def`, by the reader's number
/// conventions. A number or a formula of constants must lie in the field's
/// range; a formula that names a parameter is the simulator's to evaluate.
pub fn read_number_source(
    def: &PropertyDefinition,
    text: &str,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<NumberSource, String> {
    let typed = typed_spelling(def, text, policy);
    let text = typed.trim();
    if text.is_empty() {
        return if def.required {
            Err(format!("{} is required.", def.display_name))
        } else {
            Ok(NumberSource::Empty)
        };
    }
    let quantity = |text: &str| stated_unit(def).read(text, policy, locale);
    let refused = match quantity(text) {
        Ok(value) => {
            def.validate(&PropertyValue::number(value))?;
            return Ok(NumberSource::Quantity(value));
        }
        // The simulator would take the text for another number than the
        // reader means, so it is no formula either.
        Err(error @ QuantityInputError::SpiceReadsDifferently(_)) => return Err(error.to_string()),
        Err(error) => error,
    };
    read_formula(def, text, &refused.to_string()).or_else(|error| {
        let value = resistor_code_spelling(text)
            .and_then(|spelled| quantity(&spelled).ok())
            .ok_or(error)?;
        def.validate(&PropertyValue::number(value))?;
        Ok(NumberSource::Quantity(value))
    })
}

/// What is typed in `def` in the simulator's spelling, which stored text and
/// formulas are read in: a bare `M` is mega in a field, and always where the
/// field holds a Verilog-A module's number.
fn typed_spelling(
    def: &PropertyDefinition,
    text: &str,
    policy: QuantityPresentationPolicy,
) -> String {
    if def.verilog_numbers {
        deck_number_spelling(text)
    } else {
        policy.deck_spelling(text)
    }
}

/// `text` as a formula. `not_a_quantity` is why it is no number of the
/// field's quantity.
fn read_formula(
    def: &PropertyDefinition,
    text: &str,
    not_a_quantity: &str,
) -> Result<NumberSource, String> {
    let inner = text
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'));
    let source = inner.unwrap_or(text).trim();
    let refused = |error: ExprError| format!("{} expression: {error}", def.display_name);
    let parsed = parse_expression(source).map_err(refused)?;
    let value = match evaluate(&parsed, &ParamContext::new()) {
        Ok(value) => {
            if inner.is_none() && is_literal(&parsed) {
                // A number with a unit that is not the field's, or with
                // letters after it that a formula would pass over.
                if property_quantity_kind(def) != QuantityInputKind::EngineeringScalar
                    || parse_spice_value_complete(source).is_err()
                {
                    return Err(not_a_quantity.to_owned());
                }
                def.validate(&PropertyValue::number(value))?;
                return Ok(NumberSource::Quantity(value));
            }
            def.validate(&PropertyValue::number(value))?;
            Some(value)
        }
        // A parameter of the design, or one of its own .func functions.
        Err(
            ExprError::UndefinedParam(_)
            | ExprError::UnknownFunction(_)
            | ExprError::InstanceFunction(_),
        ) => None,
        Err(error) => return Err(refused(error)),
    };
    Ok(NumberSource::Formula {
        source: source.to_owned(),
        braced: inner.is_some(),
        value,
    })
}

/// What the formula `text` comes to, in braces or not, where it names no
/// parameter. A number is no formula.
pub fn formula_result(text: &str) -> Option<f64> {
    let text = text.trim();
    let text = text
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
        .unwrap_or(text);
    let formula = parse_expression(text.trim()).ok()?;
    if is_literal(&formula) {
        return None;
    }
    evaluate(&formula, &ParamContext::new())
        .ok()
        .filter(|value| value.is_finite())
}

/// The number `text` comes to without a parameter: a number or a formula of
/// constants, in braces or not.
pub fn constant_value(text: &str) -> Option<f64> {
    let mut text = text.trim();
    while let Some(inner) = text
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
    {
        text = inner.trim();
    }
    rspice_vocabulary::quantity::parse_engineering_value(text)
        .ok()
        .or_else(|| evaluate(&parse_expression(text).ok()?, &ParamContext::new()).ok())
        .filter(|value| value.is_finite())
}

/// Whether `expression` is one number, signed or not.
fn is_literal(expression: &Expr) -> bool {
    match expression {
        Expr::Number(_) => true,
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            operand,
        } => matches!(**operand, Expr::Number(_)),
        _ => false,
    }
}

/// The text the field `def` stores for `source`, which was typed as `typed`,
/// so that the simulator reads the value the reader typed.
///
/// A number stays as it was typed where the simulator reads the same value
/// from that text: a pulse width typed `49n` stays `49n`. `49 ns`, `3,3` and
/// `300 K` are stored as the numbers they mean, and a typed `10M` as `10Meg`
/// unless the simulator is to read it. A formula stays as typed, in braces
/// unless it is one parameter's name.
pub fn stored_number_text(def: &PropertyDefinition, typed: &str, source: &NumberSource) -> String {
    let value = match source {
        NumberSource::Empty => return String::new(),
        // A count is stored as the whole number it is.
        NumberSource::Formula {
            value: Some(value), ..
        } if def.integer => return value.to_string(),
        NumberSource::Formula { source, braced, .. } => {
            return if !braced && crate::parameters::valid_parameter_name(source) {
                source.clone()
            } else {
                format!("{{{source}}}")
            };
        }
        NumberSource::Quantity(value) => *value,
    };
    let means_it = |text: &str| {
        parse_spice_value_complete(text)
            .is_ok_and(|read| (read - value).abs() <= 1e-12 * value.abs())
    };
    let respelled = deck_number_spelling(typed);
    let typed = if means_it(&respelled) {
        return respelled;
    } else {
        typed.trim()
    };
    if means_it(typed) {
        return typed.to_owned();
    }
    // The same characters without what the simulator has no reading for.
    let plain: String = typed
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .map(|ch| match ch {
            ',' => '.',
            '\u{b5}' | '\u{3bc}' => 'u',
            '\u{2212}' => '-',
            ch => ch,
        })
        .collect();
    if means_it(&plain) {
        return plain;
    }
    let number = plain.trim_end_matches(|ch: char| !ch.is_ascii_digit());
    if means_it(number) {
        return number.to_owned();
    }
    exact_engineering_value(value)
}

/// The engineering spelling of a value written in resistor code, where the
/// scale letter stands in the decimal point (IEC 60062): `4k7` is `4.7k`,
/// `1R5` is `1.5`, `2M2` is `2.2Meg`, `6n8` is `6.8n`. `None` for any other
/// text, so `1N4148`, `10k` and `1.5k` are left to the ordinary parser.
///
/// A part's field reads this spelling; the number parser itself does not, so
/// the deck, the plan and a measurement never take `4k7` for a number.
pub fn resistor_code_spelling(text: &str) -> Option<String> {
    let text = text.trim();
    let (index, letter) = text.char_indices().find(|(_, c)| !c.is_ascii_digit())?;
    let whole = &text[..index];
    let fraction = &text[index + letter.len_utf8()..];
    if whole.is_empty() || fraction.is_empty() || !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let scale = match letter {
        'R' | 'r' => "",
        'p' => "p",
        'n' => "n",
        'u' | '\u{b5}' | '\u{3bc}' => "u",
        'm' => "m",
        'k' | 'K' => "k",
        'M' => "Meg",
        'G' => "G",
        'T' => "T",
        _ => return None,
    };
    Some(format!("{whole}.{fraction}{scale}"))
}

/// Read a number field that does not take the start of a number for one.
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

fn has_incomplete_exponent(source: &str) -> bool {
    let Some(index) = source.rfind(['e', 'E']) else {
        return false;
    };
    let (coefficient, exponent) = source.split_at(index);
    coefficient.parse::<f64>().is_ok() && matches!(exponent, "e" | "E" | "e+" | "E+" | "e-" | "E-")
}

/// What the number field `def` holds once `text` is typed in it: a number for
/// a number or a formula of constants, else the formula without its braces.
pub fn parse_expression_source(
    def: &PropertyDefinition,
    text: &str,
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
) -> Result<PropertyValue, String> {
    read_number_source(def, text, quantity_policy, number_locale).map(property_value)
}

/// What the text a part stores for the number field `def` says, read as the
/// simulator reads it rather than by a reader's number conventions.
pub fn parse_stored_source(def: &PropertyDefinition, text: &str) -> Result<PropertyValue, String> {
    let text = text.trim();
    if let Ok(value) = parse_spice_value_complete(text) {
        let value = PropertyValue::number(value);
        def.validate(&value)?;
        return Ok(value);
    }
    if text.is_empty() {
        return Ok(PropertyValue::Expression(String::new()));
    }
    read_formula(def, text, &format!("{} needs a number", def.display_name)).map(property_value)
}

fn property_value(source: NumberSource) -> PropertyValue {
    match source {
        NumberSource::Empty => PropertyValue::Expression(String::new()),
        NumberSource::Quantity(value)
        | NumberSource::Formula {
            value: Some(value), ..
        } => PropertyValue::number(value),
        NumberSource::Formula { source, .. } => PropertyValue::Expression(source),
    }
}

/// The unit the field `def` states, and whether its number is a value in it
/// or the difference between two: `temp` is a device's temperature, any other
/// field in degrees Celsius a rise.
fn stated_unit(def: &PropertyDefinition) -> StatedUnit<'_> {
    let unit = def.unit.as_deref().unwrap_or_default();
    if unit == "°C" && !def.name.eq_ignore_ascii_case("temp") {
        StatedUnit::difference_in(unit)
    } else {
        StatedUnit::of(unit)
    }
}

pub fn property_quantity_kind(def: &PropertyDefinition) -> QuantityInputKind {
    stated_unit(def).kind()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::properties::PropertyType;
    use rspice_vocabulary::quantity::parse_ui_quantity;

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
        // Typed in a field, a bare M is mega; in stored text it is milli.
        for (typed, stored) in [("10M", "10Meg"), ("{10M}", "{10Meg}"), ("10m", "10m")] {
            let source =
                read_number_source(&spice, typed, Default::default(), Default::default()).unwrap();
            assert_eq!(stored_number_text(&spice, typed, &source), stored);
            assert_eq!(read(&spice, typed), read(&spice, stored));
        }
        assert_eq!(
            parse_stored_source(&spice, "10M"),
            Ok(PropertyValue::number(0.01))
        );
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
            parse_number_source(
                &phase,
                "1.5707963267948966 rad",
                Default::default(),
                Default::default()
            ),
            Ok(PropertyValue::number(90.0))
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
                        // A field stores a typed bare M as `Meg`.
                        let stored = match suffixes {
                            EngineeringSuffixPolicy::StrictRspice => deck_number_spelling(&text),
                            EngineeringSuffixPolicy::ClassicSpiceCompatibility => text.clone(),
                        };
                        let engine = 2.0 * spice_suffix_scale(&stored[1..]).0;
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

        // A function may be one the design's own model text defines.
        assert_eq!(
            parse_expression_source(&definition, "rt(1)", policy, locale),
            Ok(PropertyValue::Expression("rt(1)".to_owned()))
        );
    }

    /// A resistance, a capacitance and an inductance written in resistor
    /// code read as the value the code stands for; text that is not resistor
    /// code is refused as before, with the parser's own reason.
    #[test]
    fn a_value_field_reads_resistor_code() {
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();
        let catalog = crate::properties::PropertyCatalog::shared();
        let primary = |kind: crate::schematic::component_type::ComponentType, name: &str| {
            catalog
                .get(kind)
                .and_then(|sheet| sheet.get(name))
                .cloned()
                .expect("the primary property")
        };
        let read = |definition: &PropertyDefinition, text: &str| {
            parse_expression_source(definition, text, policy, locale)
        };
        let resistance = primary(
            crate::schematic::component_type::ComponentType::Resistor,
            "r",
        );
        let capacitance = primary(
            crate::schematic::component_type::ComponentType::Capacitor,
            "c",
        );
        for (definition, text, expected) in [
            (&resistance, "4k7", 4.7e3),
            (&resistance, "1R5", 1.5),
            (&resistance, "2M2", 2.2e6),
            (&capacitance, "6n8", 6.8e-9),
            (&capacitance, "4u7", 4.7e-6),
        ] {
            let Ok(PropertyValue::Number { value, .. }) = read(definition, text) else {
                panic!("{text} reads as a number");
            };
            assert!(
                (value - expected).abs() <= 1e-12 * expected,
                "{text} reads {value}"
            );
        }
        assert_eq!(resistor_code_spelling("4k7").as_deref(), Some("4.7k"));
        assert_eq!(resistor_code_spelling("1N4148"), None);
        assert_eq!(resistor_code_spelling("10k"), None);
        assert_eq!(resistor_code_spelling("1.5k"), None);
        assert!(read(&resistance, "1k5k").is_err());
    }
}
