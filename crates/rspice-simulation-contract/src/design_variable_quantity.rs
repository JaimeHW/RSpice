//! The quantity a design variable is labelled with, and the units a value
//! of that label may be written with.

use rspice_vocabulary::quantity::{
    QuantityInputError, QuantityPresentationPolicy, StatedUnit, UiNumberLocale,
};
use serde::{Deserialize, Serialize};

/// The physical quantity a design variable is labelled with. It is a label: a
/// value may carry the label's unit or none, and the unit never refuses a
/// number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesignVariableQuantity {
    Resistance,
    Capacitance,
    Voltage,
    Current,
    Temperature,
    Dimensionless,
}

impl DesignVariableQuantity {
    pub const ALL: [Self; 6] = [
        Self::Resistance,
        Self::Capacitance,
        Self::Voltage,
        Self::Current,
        Self::Temperature,
        Self::Dimensionless,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Resistance => "Resistance",
            Self::Capacitance => "Capacitance",
            Self::Voltage => "Voltage",
            Self::Current => "Current",
            Self::Temperature => "Temperature",
            Self::Dimensionless => "Dimensionless",
        }
    }
}

impl DesignVariableQuantity {
    /// The units a value of this label may be written with. `ohm` is read in
    /// any case; a one-letter unit only as SI spells it, because a lower-case
    /// letter after a number is SPICE's scale factor (`10f` is ten femto).
    const fn units(self) -> &'static [&'static str] {
        match self {
            Self::Resistance => &["ohm", "\u{3a9}"],
            Self::Capacitance => &["F"],
            Self::Voltage => &["V"],
            Self::Current => &["A"],
            Self::Temperature => &["\u{b0}C"],
            Self::Dimensionless => &[],
        }
    }

    /// The unit a value of this label is in, by its symbol; empty for a
    /// plain number.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Resistance => "\u{3a9}",
            Self::Capacitance => "F",
            Self::Voltage => "V",
            Self::Current => "A",
            Self::Temperature => "\u{b0}C",
            Self::Dimensionless => "",
        }
    }
}

/// `typed` as a variable labelled `quantity` holds it: a number as a netlist
/// spells it, without its unit, and any other text as it stands. The unit
/// may be another quantity's, since a label never refuses a number.
///
/// # Errors
///
/// How to write a number that can be read in two ways.
pub fn typed_text(
    typed: &str,
    quantity: DesignVariableQuantity,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<String, String> {
    let quantity = quantity_written(typed).unwrap_or(quantity);
    let read = |unit| StatedUnit::of(unit).deck_text(typed, policy, locale);
    match read(quantity.symbol()) {
        Ok(text) => Ok(text),
        Err(error) if error.asks_for_another_spelling() => Err(error.to_string()),
        Err(_) => Ok(read("").unwrap_or_else(|_| typed.trim().to_owned())),
    }
}

/// `typed` as a field that takes a number of `unit` alone holds it.
///
/// # Errors
///
/// How to write a number that can be read in two ways, or which units the
/// field takes, where the number has another.
pub fn typed_quantity(
    typed: &str,
    unit: StatedUnit<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<String, String> {
    match unit.deck_text(typed, policy, locale) {
        Ok(text) => Ok(text),
        Err(error)
            if error.asks_for_another_spelling()
                || matches!(
                    error,
                    QuantityInputError::UnexpectedUnit { .. }
                        | QuantityInputError::MissingUnit { .. }
                ) =>
        {
            let reason = error.to_string();
            Err(if reason.ends_with('.') {
                reason
            } else {
                format!("{reason}.")
            })
        }
        Err(_) => Ok(typed.trim().to_owned()),
    }
}

/// `text` as the engine reads it for a variable labelled `quantity`, when it
/// is one number written with a unit; `None` when it is not, and the text is
/// then the engine's to read as it stands.
///
/// The label's unit is read off, with or without a space before it, and the
/// scale prefix in front of it is kept as the engine spells it: `1.8 V` is
/// `1.8`, `100 nF` is `100n`, `10 kohm` is `10k`, and `1 M\u{3a9}` is `1Meg`,
/// because a prefix in front of a unit is SI's, where `M` is mega. Any other
/// word after a space is read as the engine reads a suffix written against
/// the number (`1.8 V` on a variable with no label is `1.8V`, which is 1.8).
/// A number with no unit at all is left alone: `1.8m` is 1.8 milli, as SPICE
/// reads it.
pub fn number_written_with_unit(text: &str, quantity: DesignVariableQuantity) -> Option<String> {
    let text = text.trim();
    for unit in quantity.units() {
        let Some(scaled) = strip_unit(text, unit) else {
            continue;
        };
        let (number, prefix) = split_number(scaled.trim_end())?;
        let prefix = if prefix == "M" { "Meg" } else { prefix };
        return Some(format!("{number}{prefix}"));
    }
    let (number, word) = text.split_once(char::is_whitespace)?;
    let word = word.trim();
    let reads_as_number = split_number(number).is_some_and(|(_, prefix)| prefix.is_empty());
    (reads_as_number && !word.is_empty() && word.chars().all(char::is_alphabetic))
        .then(|| format!("{number}{word}"))
}

/// The quantity whose unit `text` is written in, when it is one number
/// written with a unit (`1kohm`, `1.8 V`, `100nF`), or `None` for a number
/// written without one. Units are read as [`number_written_with_unit`] reads
/// them: a one-letter unit only as SI spells it, so `1a` is SPICE's atto and
/// not an ampere.
#[must_use]
pub fn quantity_written(text: &str) -> Option<DesignVariableQuantity> {
    let text = text.trim();
    DesignVariableQuantity::ALL.into_iter().find(|quantity| {
        quantity.units().iter().any(|unit| {
            strip_unit(text, unit)
                .and_then(|scaled| split_number(scaled.trim_end()))
                .is_some()
        })
    })
}

impl DesignVariableQuantity {
    /// The quantity as a sentence names it: "a resistance".
    #[must_use]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Resistance => "a resistance",
            Self::Capacitance => "a capacitance",
            Self::Voltage => "a voltage",
            Self::Current => "a current",
            Self::Temperature => "a temperature",
            Self::Dimensionless => "a number",
        }
    }
}

/// Why `text` cannot be the value of a variable labelled `quantity`, or
/// `None` when it can.
///
/// A temperature is in degrees Celsius, as every RSpice temperature is. One
/// written in kelvin, `300 K` or `300K`, would otherwise reach the engine as
/// SPICE reads it, 300 kilo; it is refused, saying what it is in \u{b0}C.
/// Outside a temperature `K` stays SPICE's kilo.
pub fn unit_refusal(text: &str, quantity: DesignVariableQuantity) -> Option<String> {
    if !matches!(quantity, DesignVariableQuantity::Temperature) {
        return None;
    }
    let text = text.trim();
    let text = text
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
        .unwrap_or(text)
        .trim();
    let number = text.strip_suffix('K')?;
    let number = number.strip_suffix('\u{b0}').unwrap_or(number).trim_end();
    let (digits, prefix) = split_number(number)?;
    if !prefix.is_empty() {
        return None;
    }
    let kelvin = digits.parse::<f64>().ok()?;
    // As many decimals as were typed, and at least the two 273.15 carries.
    let decimals = digits
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len())
        .max(2);
    let celsius = format!("{:.*}", decimals, kelvin - 273.15);
    let celsius = celsius.trim_end_matches('0').trim_end_matches('.');
    let celsius = if celsius == "-0" { "0" } else { celsius };
    Some(format!(
        "Temperatures are in \u{b0}C ({digits} K is {celsius} \u{b0}C)"
    ))
}

/// Why a value does not read as one number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NumberRefusal {
    /// It is written in a unit its quantity refuses; the reason says what it
    /// is in the quantity's own unit.
    Unit(String),
    /// It names a variable, so it is a number only once the plan resolves it.
    NamesVariable,
    /// It does not read as a number. The hint, when there is one, says in
    /// the reader's words what to write instead; the parser's own reason is
    /// never shown, since it names the parser's workings, not the value.
    Unreadable(Option<String>),
}

/// `text` as the one number it writes for a value of `quantity`, read as the
/// engine reads a variable's value: a number with or without its unit, with
/// SPICE's scale factors, or an expression of numbers. Every number a test
/// holds, a variable's value or a run-set axis's, is read here, so `1kohm`
/// is one thousand on every page.
pub fn read_number(text: &str, quantity: DesignVariableQuantity) -> Result<f64, NumberRefusal> {
    use rspice_core::netlist::expr::{ExprError, ParamContext, evaluate, parse_expression};

    if let Some(reason) = unit_refusal(text, quantity) {
        return Err(NumberRefusal::Unit(reason));
    }
    let unreadable = || NumberRefusal::Unreadable(decimal_point_hint(text, quantity));
    let expression = parse_expression(&crate::design_variable::deck_text(text, quantity))
        .map_err(|_| unreadable())?;
    match evaluate(&expression, &ParamContext::new()) {
        Ok(value) if value.is_finite() => Ok(value),
        Err(ExprError::UndefinedParam(_)) => Err(NumberRefusal::NamesVariable),
        Ok(_) | Err(_) => Err(unreadable()),
    }
}

/// "decimals take a point: 4.7k" for `4,7k`: text that writes a decimal
/// comma, a comma between two digits, and reads as a number once each such
/// comma is a point. `None` for any other text that does not read.
fn decimal_point_hint(text: &str, quantity: DesignVariableQuantity) -> Option<String> {
    let text = text.trim();
    let characters: Vec<char> = text.chars().collect();
    let digit_at = |index: usize| characters.get(index).is_some_and(char::is_ascii_digit);
    let mut pointed = String::with_capacity(text.len());
    let mut commas = false;
    for (index, &character) in characters.iter().enumerate() {
        if character == ',' && index > 0 && digit_at(index - 1) && digit_at(index + 1) {
            pointed.push('.');
            commas = true;
        } else {
            pointed.push(character);
        }
    }
    (commas && read_number(&pointed, quantity).is_ok())
        .then(|| format!("decimals take a point: {pointed}"))
}

/// `text` without `unit` at its end, or `None` when it does not end in it.
fn strip_unit<'a>(text: &'a str, unit: &str) -> Option<&'a str> {
    if unit.len() > 1 && unit.is_ascii() {
        let split = text.len().checked_sub(unit.len())?;
        text.get(split..)
            .filter(|tail| tail.eq_ignore_ascii_case(unit))
            .map(|_| &text[..split])
    } else {
        text.strip_suffix(unit)
    }
}

/// `text` as a decimal number and the scale prefix after it (letters only,
/// a space between the two allowed), or `None` when it is not one.
fn split_number(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut end = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        end += 1;
    }
    let digits_start = end;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
    }
    if !text[digits_start..end]
        .bytes()
        .any(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut exponent = end + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        if bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            while bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
                exponent += 1;
            }
            end = exponent;
        }
    }
    let prefix = text[end..].trim_start();
    prefix
        .chars()
        .all(char::is_alphabetic)
        .then_some((&text[..end], prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::design_variable::DesignVariable;
    use crate::design_variable_resolution::resolve_design_variables;

    fn resolved(text: &str, quantity: DesignVariableQuantity) -> f64 {
        let variable = DesignVariable::new("X", text, quantity, "", None, true)
            .unwrap_or_else(|error| panic!("{text} is refused: {error}"));
        *resolve_design_variables(&[variable])
            .value(0)
            .unwrap()
            .as_ref()
            .unwrap_or_else(|error| panic!("{text} does not resolve: {error}"))
    }

    fn close(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() <= expected.abs() * 1e-12
    }

    /// A voltage needs no unit, takes one when it is typed, and a scale
    /// factor without a unit reads as SPICE reads it.
    #[test]
    fn a_plain_number_needs_no_unit() {
        use DesignVariableQuantity::{Capacitance, Dimensionless, Resistance, Voltage};
        for text in ["1.8", "1.8V", "1.8 V"] {
            assert_eq!(resolved(text, Voltage), 1.8, "{text}");
        }
        assert!(close(resolved("1.8m", Voltage), 0.0018));
        assert!(close(resolved("1.8 mV", Voltage), 0.0018));
        assert_eq!(resolved("10 kohm", Resistance), 10e3);
        assert_eq!(resolved("1 M\u{3a9}", Resistance), 1e6);
        assert!(close(resolved("100 nF", Capacitance), 100e-9));
        assert!(close(resolved("1e-12F", Capacitance), 1e-12));
        assert_eq!(resolved("1.8 V", Dimensionless), 1.8);
    }

    /// A temperature is in \u{b0}C: one written in kelvin is kept, and has no
    /// value but the error saying what it is in \u{b0}C. `27` and `27C` are
    /// degrees Celsius, and outside a temperature `K` is SPICE's kilo.
    #[test]
    fn a_temperature_in_kelvin_is_an_error_that_converts_it() {
        use DesignVariableQuantity::{Dimensionless, Resistance, Temperature};
        for (text, expected) in [
            (
                "300 K",
                "Temperatures are in \u{b0}C (300 K is 26.85 \u{b0}C)",
            ),
            (
                "300K",
                "Temperatures are in \u{b0}C (300 K is 26.85 \u{b0}C)",
            ),
            (
                "300 \u{b0}K",
                "Temperatures are in \u{b0}C (300 K is 26.85 \u{b0}C)",
            ),
            (
                "77 K",
                "Temperatures are in \u{b0}C (77 K is -196.15 \u{b0}C)",
            ),
            (
                "273.15K",
                "Temperatures are in \u{b0}C (273.15 K is 0 \u{b0}C)",
            ),
        ] {
            let variable = DesignVariable::new("TJ", text, Temperature, "", None, false)
                .unwrap_or_else(|error| panic!("{text} is refused by the store: {error}"));
            assert_eq!(
                resolve_design_variables(&[variable]).value(0),
                Some(&Err(crate::design_variable_resolution::Unresolved::Reason(
                    expected.to_owned()
                ))),
                "{text}"
            );
        }
        for text in ["27", "27C", "27 \u{b0}C"] {
            assert_eq!(resolved(text, Temperature), 27.0, "{text}");
        }
        assert_eq!(resolved("300K", Dimensionless), 300e3);
        assert_eq!(resolved("300 K", Dimensionless), 300e3);
        assert_eq!(resolved("1K", Resistance), 1e3);
    }
}
