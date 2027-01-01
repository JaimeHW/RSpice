//! Parsing a typed quantity.
//!
//! Accepts SPICE suffixes, engineering prefixes, and plain exponents,
//! resolved against the field's expected kind. A typed `M` is mega, as every
//! editor's fields read it, unless the reader chose SPICE's spelling, where it
//! is milli and mega is `Meg`. In a time it is refused, for the reader may
//! mean either.

use std::fmt;

use super::engineering::scaled_decimal;
use super::typed::{is_million_seconds, million_seconds};
use super::{
    DecimalSeparatorInput, EngineeringSuffixPolicy, QuantityPresentationPolicy, TimeFrequencyInput,
};

/// Quantity expected by one typed UI field. Returned values use SI base units:
/// seconds, hertz, kelvin, or radians.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuantityInputKind {
    /// Unit is supplied by the surrounding property schema. The field accepts
    /// only a number plus an engineering multiplier.
    EngineeringScalar,
    Time,
    Frequency,
    Temperature,
    /// A temperature interval. Unlike [`Self::Temperature`], no absolute
    /// scale offset is applied (1 K == 1 °C; Fahrenheit intervals scale).
    TemperatureDelta,
    Angle,
}

/// Locale information supplied by the platform boundary. No locale is
/// guessed or embedded in the engineering domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UiNumberLocale {
    pub decimal_separator: Option<char>,
}

/// Parse one interactive quantity field into its SI base value.
///
/// This parser is intentionally unrelated to the SPICE deck parser. It never
/// changes a deck dialect and never infers layout database units.
pub fn parse_ui_quantity(
    text: &str,
    kind: QuantityInputKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<f64, QuantityInputError> {
    let source = normalize_decimal_separator(text.trim(), policy, locale)?;
    if source.is_empty() {
        return Err(QuantityInputError::Empty);
    }
    match source.to_ascii_lowercase().as_str() {
        "nan" | "+nan" | "-nan" => return Err(QuantityInputError::InvalidNumber(source)),
        "inf" | "+inf" | "-inf" | "infinity" | "+infinity" | "-infinity" => {
            return Err(QuantityInputError::NonFinite);
        }
        _ => {}
    }
    let split = numeric_prefix_len(&source);
    if split == 0 {
        return Err(QuantityInputError::InvalidNumber(source));
    }
    let (number, suffix) = source.split_at(split);
    let value = number
        .parse::<f64>()
        .map_err(|_| QuantityInputError::InvalidNumber(source.clone()))?;
    if !value.is_finite() {
        return Err(QuantityInputError::NonFinite);
    }
    let suffix = suffix.trim();
    // Zero is zero in every unit, so a bare 0 needs none. An absolute
    // temperature is the one exception: 0 °C is not 0 K.
    if value == 0.0 && suffix.is_empty() && kind != QuantityInputKind::Temperature {
        return Ok(0.0);
    }

    let typed = source.as_str();
    let si = match kind {
        QuantityInputKind::EngineeringScalar => scaled_decimal(
            number,
            value,
            parse_prefix(
                typed,
                mega_spelled_out(suffix, policy.engineering_suffixes),
                "",
                policy.engineering_suffixes,
            )?,
        ),
        QuantityInputKind::Time => {
            parse_time_or_frequency(typed, number, value, suffix, "s", policy)?
        }
        QuantityInputKind::Frequency => {
            if let Some(prefix) = strip_unit(suffix, "rad/s", policy.engineering_suffixes) {
                value * parse_prefix(typed, prefix, "rad/s", policy.engineering_suffixes)?
                    / std::f64::consts::TAU
            } else {
                parse_time_or_frequency(typed, number, value, suffix, "Hz", policy)?
            }
        }
        QuantityInputKind::Temperature => parse_temperature(typed, value, suffix)?,
        QuantityInputKind::TemperatureDelta => parse_temperature_delta(typed, value, suffix)?,
        QuantityInputKind::Angle => parse_angle(typed, value, suffix)?,
    };

    if !si.is_finite() {
        return Err(QuantityInputError::NonFinite);
    }
    Ok(si)
}

/// The decimal mark in force: a point, or the computer's where the reader
/// follows it.
pub(super) fn decimal_mark(
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<char, QuantityInputError> {
    let decimal = match policy.decimal_separator_input {
        DecimalSeparatorInput::PeriodEverywhere => '.',
        DecimalSeparatorInput::LocaleAwareUiPortableFiles => {
            locale.decimal_separator.unwrap_or('.')
        }
    };
    if decimal == '.' || decimal == ',' {
        Ok(decimal)
    } else {
        Err(QuantityInputError::UnsupportedDecimalSeparator(decimal))
    }
}

fn normalize_decimal_separator(
    text: &str,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<String, QuantityInputError> {
    let decimal = decimal_mark(policy, locale)?;
    // A minus sign copied from a table is the one a keyboard has.
    let text = text.replace('\u{2212}', "-");
    if decimal == ',' {
        if text.contains('.') && text.contains(',') {
            return Err(QuantityInputError::AmbiguousDecimalSeparator);
        }
        Ok(text.replace(',', "."))
    } else if text.contains(',') {
        if text.contains('.') || text.matches(',').count() > 1 {
            return Err(QuantityInputError::AmbiguousDecimalSeparator);
        }
        Err(QuantityInputError::DecimalComma {
            pointed: text.replace(',', "."),
        })
    } else {
        Ok(text)
    }
}

/// What follows the number `text` begins with, trimmed.
pub(super) fn suffix_of(text: &str) -> &str {
    // The marks replaced are as long as what replaces them, but for the
    // minus sign.
    let number = text.trim().trim_start_matches('\u{2212}');
    number[numeric_prefix_len(&number.replace(',', "."))..].trim()
}

pub(super) fn numeric_prefix_len(source: &str) -> usize {
    let bytes = source.as_bytes();
    let mut index = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let mut digits = 0;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
        digits += 1;
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return 0;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        let exponent_start = index;
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let mut exponent_digits = 0;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
            exponent_digits += 1;
        }
        if exponent_digits == 0 {
            return exponent_start;
        }
    }
    index
}

fn parse_time_or_frequency(
    typed: &str,
    number: &str,
    value: f64,
    suffix: &str,
    unit: &'static str,
    policy: QuantityPresentationPolicy,
) -> Result<f64, QuantityInputError> {
    let infer = policy.time_frequency_input == TimeFrequencyInput::InferFromFieldQuantity;
    let takes = if unit == "s" {
        "a time takes s, ms, us, ns or ps"
    } else {
        "a frequency takes Hz, kHz, MHz or GHz"
    };
    if suffix.is_empty() {
        return if infer {
            Ok(value)
        } else {
            Err(QuantityInputError::unit(typed, suffix, takes))
        };
    }
    if let Some(prefix) = strip_unit(suffix, unit, policy.engineering_suffixes) {
        return Ok(scaled_decimal(
            number,
            value,
            parse_prefix(typed, prefix, unit, policy.engineering_suffixes)?,
        ));
    }
    if infer && is_million_seconds(QuantityInputKind::Time, suffix, policy) && unit == "s" {
        return Err(million_seconds(number));
    }
    let suffix_read = match unit {
        "Hz" => mega_spelled_out(suffix, policy.engineering_suffixes),
        _ => suffix,
    };
    match bare_scale(number, value, suffix_read) {
        Some(read) if infer => Ok(read),
        _ => Err(QuantityInputError::unit(typed, suffix, takes)),
    }
}

/// A bare `M` as the engine spells the mega it means, unless the reader chose
/// SPICE's spelling.
fn mega_spelled_out(suffix: &str, policy: EngineeringSuffixPolicy) -> &str {
    if suffix == "M" && policy == EngineeringSuffixPolicy::StrictRspice {
        "Meg"
    } else {
        suffix
    }
}

/// What a number whose suffix is typed without the field's unit comes to, the
/// way a SPICE deck writes a time: `49n`, `2.5p`, `10meg`, `1m`.
///
/// Read as the engine reads the same text, case folded, so a value typed here
/// and the same characters in a deck are one number. `None` when the suffix is
/// no scale at all.
fn bare_scale(number: &str, value: f64, suffix: &str) -> Option<f64> {
    let multiplier = match suffix.to_ascii_lowercase().as_str() {
        "f" => 1e-15,
        "p" => 1e-12,
        "n" => 1e-9,
        "u" | "\u{b5}" | "\u{3bc}" => 1e-6,
        "m" => 1e-3,
        "k" => 1e3,
        "meg" => 1e6,
        "g" => 1e9,
        "t" => 1e12,
        _ => return None,
    };
    Some(scaled_decimal(number, value, multiplier))
}

/// `suffix` without the field's `unit` at its end. SPICE spelling folds case,
/// so `1MS` and `10KHZ` carry their units there as well.
fn strip_unit<'a>(suffix: &'a str, unit: &str, policy: EngineeringSuffixPolicy) -> Option<&'a str> {
    match policy {
        EngineeringSuffixPolicy::StrictRspice => suffix.strip_suffix(unit),
        EngineeringSuffixPolicy::ClassicSpiceCompatibility => {
            let split = suffix.len().checked_sub(unit.len())?;
            (suffix.is_char_boundary(split) && suffix[split..].eq_ignore_ascii_case(unit))
                .then(|| &suffix[..split])
        }
    }
}

/// The decade a field's engineering prefix names, under the field's policy.
///
/// `unit` is the unit typed after the prefix (empty for a field whose unit
/// comes from its schema). It matters because SPICE reads the two together:
/// `MHz` is megahertz but `Ms` is a millisecond.
///
/// SPICE spelling reads the prefix and unit exactly as the engine's deck
/// lexer does, through [`spice_suffix_scale`]. Strict spelling keeps its own
/// case-sensitive table, so that `M` and `m` can be told apart where a human
/// is looking at the letter, and refuses the few spellings the engine would
/// read as another value (`mHz`, `Ms`), so that a typed field never means
/// one thing and runs another.
///
/// Neither policy has atto. `a` is a unit letter — the `A` of a one-ampere
/// source — in every reader a typed value travels through, the engine's own
/// deck lexer included.
fn parse_prefix(
    typed: &str,
    prefix: &str,
    unit: &str,
    policy: EngineeringSuffixPolicy,
) -> Result<f64, QuantityInputError> {
    let unknown = || QuantityInputError::UnknownEngineeringPrefix {
        typed: typed.to_owned(),
        prefix: prefix.to_owned(),
    };
    let spelled = format!("{prefix}{unit}");
    let (engine, consumed) = spice_suffix_scale(&spelled);
    // Whether the engine reads the typed prefix as a scale factor, rather than
    // stopping inside it or taking its letter for a unit (`A`, `V`, `S`).
    let engine_reads_prefix =
        prefix.is_empty() || (consumed >= prefix.chars().count() && engine != 1.0);
    match policy {
        EngineeringSuffixPolicy::StrictRspice => {
            let multiplier = match prefix {
                "" => 1.0,
                "T" => 1e12,
                "G" => 1e9,
                // A bare M arrives here spelled `Meg`.
                "M" if !unit.is_empty() => 1e6,
                "Meg" => 1e6,
                "k" => 1e3,
                "m" => 1e-3,
                "u" | "\u{b5}" | "\u{3bc}" => 1e-6,
                "n" => 1e-9,
                "p" => 1e-12,
                "f" => 1e-15,
                "mil" => 25.4e-6,
                _ => return Err(unknown()),
            };
            if engine_reads_prefix && engine != multiplier {
                return Err(QuantityInputError::SpiceReadsDifferently(spelled));
            }
            Ok(multiplier)
        }
        EngineeringSuffixPolicy::ClassicSpiceCompatibility if engine_reads_prefix => Ok(engine),
        EngineeringSuffixPolicy::ClassicSpiceCompatibility => Err(unknown()),
    }
}

/// The scale the engine's deck lexer gives the suffix at the head of `text`,
/// and how many characters of it that reading consumes.
///
/// A mirror of `rspice_core`'s `spice_suffix_scale`, which this crate cannot
/// depend on. `rspice-design` types every prefix and unit spelling into every
/// reader of this crate and into the engine, and fails if they disagree.
pub(super) fn spice_suffix_scale(text: &str) -> (f64, usize) {
    let mut chars = text.chars().collect::<Vec<_>>();
    let Some(first) = chars.first_mut() else {
        return (1.0, 0);
    };
    // U+00B5 MICRO SIGN and U+03BC GREEK SMALL LETTER MU look alike.
    if matches!(first, '\u{b5}' | '\u{3bc}') {
        *first = 'u';
    }
    let first = *first;
    if chars.len() >= 3 {
        let three = chars[..3].iter().collect::<String>().to_ascii_uppercase();
        let scale = match three.as_str() {
            "MEG" | "MHZ" => Some(1e6),
            "MIL" => Some(25.4e-6),
            "GHZ" => Some(1e9),
            "KHZ" => Some(1e3),
            "UHZ" => Some(1e-6),
            "NHZ" => Some(1e-9),
            "PHZ" => Some(1e-12),
            "FHZ" => Some(1e-15),
            "THZ" => Some(1e12),
            _ => None,
        };
        if let Some(scale) = scale {
            return (scale, 3);
        }
    }
    if chars.len() >= 2 {
        let prefix = first.to_ascii_uppercase();
        let unit = chars[1].to_ascii_uppercase();
        let scale = match unit {
            'S' | 'F' | 'H' => match prefix {
                'N' => Some(1e-9),
                'P' => Some(1e-12),
                'U' => Some(1e-6),
                'M' => Some(1e-3),
                'F' if unit == 'S' => Some(1e-15),
                _ => None,
            },
            'V' | 'A' | 'M' => match prefix {
                'T' => Some(1e12),
                'G' => Some(1e9),
                'K' => Some(1e3),
                'M' => Some(1e-3),
                'U' => Some(1e-6),
                'N' => Some(1e-9),
                'P' => Some(1e-12),
                'F' => Some(1e-15),
                _ => None,
            },
            _ => None,
        };
        if let Some(scale) = scale {
            return (scale, 2);
        }
    }
    match first.to_ascii_uppercase() {
        'T' => (1e12, 1),
        'G' => (1e9, 1),
        'K' => (1e3, 1),
        'M' => (1e-3, 1),
        'U' => (1e-6, 1),
        'N' => (1e-9, 1),
        'P' => (1e-12, 1),
        'F' => (1e-15, 1),
        'X' if chars.len() == 1 || !chars[1].is_ascii_alphabetic() => (1e6, 1),
        'V' | 'A' | 'S' => (1.0, 1),
        _ => (1.0, 0),
    }
}

fn parse_temperature(typed: &str, value: f64, suffix: &str) -> Result<f64, QuantityInputError> {
    let kelvin = match suffix {
        "K" => value,
        "C" | "°C" | "\u{2103}" => value + 273.15,
        "F" | "°F" => (value - 32.0) / 1.8 + 273.15,
        _ => {
            return Err(QuantityInputError::unit(
                typed,
                suffix,
                "a temperature takes K, °C or °F",
            ));
        }
    };
    if kelvin < -1e-12 {
        Err(QuantityInputError::BelowAbsoluteZero)
    } else {
        Ok(kelvin.max(0.0))
    }
}

fn parse_temperature_delta(
    typed: &str,
    value: f64,
    suffix: &str,
) -> Result<f64, QuantityInputError> {
    match suffix {
        "K" | "C" | "°C" | "\u{2103}" => Ok(value),
        "F" | "°F" => Ok(value / 1.8),
        _ => Err(QuantityInputError::unit(
            typed,
            suffix,
            "a temperature difference takes K, °C or °F",
        )),
    }
}

fn parse_angle(typed: &str, value: f64, suffix: &str) -> Result<f64, QuantityInputError> {
    match suffix {
        "rad" => Ok(value),
        "deg" | "°" => Ok(value.to_radians()),
        _ => Err(QuantityInputError::unit(
            typed,
            suffix,
            "an angle takes ° or rad",
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuantityInputError {
    Empty,
    InvalidNumber(String),
    NonFinite,
    /// No unit was typed where one is required. Carries what was typed and
    /// the units the field takes, which is what the refusal tells the reader
    /// to write.
    MissingUnit {
        typed: String,
        takes: &'static str,
    },
    /// The unit typed is not one the field takes: what was typed, the
    /// quantity it is where its unit says so, and the units the field takes.
    UnexpectedUnit {
        typed: String,
        written: Option<&'static str>,
        takes: &'static str,
    },
    /// A number that ends in letters that are not a scale: what was typed,
    /// and those letters.
    UnknownEngineeringPrefix {
        typed: String,
        prefix: String,
    },
    /// Strict spelling refuses a prefix and unit the engine reads as another
    /// value (`mHz` is megahertz to SPICE).
    SpiceReadsDifferently(String),
    /// A number with more than one mark that can be the decimal one.
    AmbiguousDecimalSeparator,
    /// A decimal comma where decimals take a point: the text with one.
    DecimalComma {
        pointed: String,
    },
    /// A number that can be read in two ways: the sentence that says both.
    TwoReadings(String),
    UnsupportedDecimalSeparator(char),
    BelowAbsoluteZero,
}

impl fmt::Display for QuantityInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("enter a value."),
            Self::InvalidNumber(value) => write!(f, "'{value}' is not a number."),
            Self::NonFinite => f.write_str("the value is too large."),
            Self::UnexpectedUnit {
                typed,
                written: Some(quantity),
                takes,
            } => write!(f, "{typed} is {quantity}; {takes}"),
            Self::MissingUnit { typed, takes } | Self::UnexpectedUnit { typed, takes, .. } => {
                write!(f, "{typed}: {takes}")
            }
            Self::UnknownEngineeringPrefix { typed, prefix } => {
                write!(
                    f,
                    "'{typed}' ends in '{prefix}', which is not a unit; use f, p, n, u, m, k, Meg, G or T."
                )
            }
            Self::SpiceReadsDifferently(spelling) => {
                write!(
                    f,
                    "SPICE reads {spelling} as another value; use an exponent"
                )
            }
            Self::AmbiguousDecimalSeparator => {
                f.write_str("Write one decimal mark, and nothing between the thousands: 1000.5.")
            }
            Self::DecimalComma { pointed } => write!(f, "Decimals take a point: {pointed}."),
            Self::TwoReadings(sentence) => f.write_str(sentence),
            Self::UnsupportedDecimalSeparator(separator) => {
                write!(f, "unsupported locale decimal separator: {separator}")
            }
            Self::BelowAbsoluteZero => f.write_str("temperature is below absolute zero"),
        }
    }
}

impl QuantityInputError {
    /// Whether the text is a number its reader has to write in another way,
    /// so that nothing else is tried on it.
    #[must_use]
    pub const fn asks_for_another_spelling(&self) -> bool {
        matches!(
            self,
            Self::SpiceReadsDifferently(_)
                | Self::AmbiguousDecimalSeparator
                | Self::DecimalComma { .. }
                | Self::TwoReadings(_)
        )
    }

    /// `typed` refused for its unit `suffix`, saying what the field `takes`.
    fn unit(typed: &str, suffix: &str, takes: &'static str) -> Self {
        let typed = typed.to_owned();
        if suffix.is_empty() {
            Self::MissingUnit { typed, takes }
        } else {
            Self::UnexpectedUnit {
                typed,
                written: quantity_in(suffix),
                takes,
            }
        }
    }
}

/// The quantity a number with the unit `suffix` is, as a sentence names it:
/// "a voltage" for `V` and `mV`. `None` for letters that are no unit.
fn quantity_in(suffix: &str) -> Option<&'static str> {
    const UNITS: [(&str, &str); 12] = [
        ("s", "a time"),
        ("Hz", "a frequency"),
        ("V", "a voltage"),
        ("A", "a current"),
        ("\u{3a9}", "a resistance"),
        ("ohm", "a resistance"),
        ("Ohm", "a resistance"),
        ("F", "a capacitance"),
        ("H", "an inductance"),
        ("\u{b0}C", "a temperature"),
        ("\u{b0}F", "a temperature"),
        ("rad", "an angle"),
    ];
    const PREFIXES: [&str; 14] = [
        "", "f", "p", "n", "u", "\u{b5}", "\u{3bc}", "m", "k", "K", "M", "Meg", "G", "T",
    ];
    UNITS.into_iter().find_map(|(unit, quantity)| {
        let prefix = suffix.strip_suffix(unit)?;
        PREFIXES.contains(&prefix).then_some(quantity)
    })
}

impl std::error::Error for QuantityInputError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quantity::{DecimalSeparatorInput, EngineeringSuffixPolicy, TimeFrequencyInput};

    #[test]
    fn strict_time_and_frequency_fields_require_explicit_units() {
        let policy = QuantityPresentationPolicy {
            time_frequency_input: TimeFrequencyInput::StrictUnitsRequired,
            ..QuantityPresentationPolicy::default()
        };
        assert_eq!(
            parse_ui_quantity(
                "10",
                QuantityInputKind::Frequency,
                policy,
                UiNumberLocale::default()
            ),
            Err(QuantityInputError::MissingUnit {
                typed: "10".to_owned(),
                takes: "a frequency takes Hz, kHz, MHz or GHz",
            })
        );
        assert_eq!(
            parse_ui_quantity(
                "10MHz",
                QuantityInputKind::Frequency,
                policy,
                UiNumberLocale::default()
            )
            .unwrap(),
            10e6
        );
        let parsed = parse_ui_quantity(
            "250ns",
            QuantityInputKind::Time,
            policy,
            UiNumberLocale::default(),
        )
        .unwrap();
        assert!((parsed - 250e-9).abs() <= f64::EPSILON * 2.0);
    }

    /// Zero needs no unit, under either input policy and in every kind of
    /// field but an absolute temperature, where 0 °C and 0 K differ.
    #[test]
    fn a_bare_zero_needs_no_unit() {
        for time_frequency_input in [
            TimeFrequencyInput::StrictUnitsRequired,
            TimeFrequencyInput::InferFromFieldQuantity,
        ] {
            let policy = QuantityPresentationPolicy {
                time_frequency_input,
                ..QuantityPresentationPolicy::default()
            };
            for kind in [
                QuantityInputKind::EngineeringScalar,
                QuantityInputKind::Time,
                QuantityInputKind::Frequency,
                QuantityInputKind::TemperatureDelta,
                QuantityInputKind::Angle,
            ] {
                for zero in ["0", "0.0", "-0", "0e3"] {
                    let parsed = parse_ui_quantity(zero, kind, policy, UiNumberLocale::default());
                    assert_eq!(parsed, Ok(0.0), "{zero} in a {kind:?} field");
                    assert!(parsed.unwrap().is_sign_positive(), "{zero}");
                }
            }
            assert!(
                parse_ui_quantity(
                    "0",
                    QuantityInputKind::Temperature,
                    policy,
                    UiNumberLocale::default()
                )
                .is_err()
            );
        }
    }

    /// A time field reads a SPICE scale suffix with no unit the way a deck
    /// does, so `49n` typed into a pulse width is 49 ns. A time refuses a bare
    /// `M`, which SPICE takes for milli and every other tool for mega, and says
    /// what to write instead. Requiring the unit refuses them all.
    #[test]
    fn a_time_or_frequency_takes_a_spice_scale_suffix_without_its_unit() {
        let infer = QuantityPresentationPolicy::default();
        let strict = QuantityPresentationPolicy {
            time_frequency_input: TimeFrequencyInput::StrictUnitsRequired,
            ..infer
        };
        let parse =
            |text, kind, policy| parse_ui_quantity(text, kind, policy, UiNumberLocale::default());
        for (text, seconds) in [
            ("49n", 49e-9),
            ("1u", 1e-6),
            ("1U", 1e-6),
            ("1µ", 1e-6),
            ("2.5p", 2.5e-12),
            ("1m", 1e-3),
            ("3f", 3e-15),
            ("2k", 2e3),
            ("1meg", 1e6),
            ("1G", 1e9),
            ("1t", 1e12),
            ("100 n", 100e-9),
        ] {
            assert_eq!(
                parse(text, QuantityInputKind::Time, infer),
                Ok(seconds),
                "{text}"
            );
            assert!(
                parse(text, QuantityInputKind::Time, strict).is_err(),
                "{text} needs its unit when units are required"
            );
        }
        for (text, hertz) in [("10k", 10e3), ("10meg", 10e6), ("10M", 10e6), ("2G", 2e9)] {
            assert_eq!(
                parse(text, QuantityInputKind::Frequency, infer),
                Ok(hertz),
                "{text}"
            );
        }
        for text in ["49x", "1mil", "1a"] {
            assert!(
                parse(text, QuantityInputKind::Time, infer).is_err(),
                "{text}"
            );
        }
    }

    /// A refusal quotes what was typed and says what to write instead, so
    /// the reader can correct the field without guessing at its syntax.
    #[test]
    fn a_refusal_says_what_to_write() {
        let infer = QuantityPresentationPolicy::default();
        let strict = QuantityPresentationPolicy {
            time_frequency_input: TimeFrequencyInput::StrictUnitsRequired,
            ..infer
        };
        for (text, kind, policy, said) in [
            (
                "49x",
                QuantityInputKind::Time,
                infer,
                "49x: a time takes s, ms, us, ns or ps",
            ),
            (
                "49",
                QuantityInputKind::Time,
                strict,
                "49: a time takes s, ms, us, ns or ps",
            ),
            (
                "49n",
                QuantityInputKind::Time,
                strict,
                "49n: a time takes s, ms, us, ns or ps",
            ),
            (
                "5 V",
                QuantityInputKind::Frequency,
                infer,
                "5 V is a voltage; a frequency takes Hz, kHz, MHz or GHz",
            ),
            (
                "2 mV",
                QuantityInputKind::Time,
                infer,
                "2 mV is a voltage; a time takes s, ms, us, ns or ps",
            ),
            (
                "25",
                QuantityInputKind::Temperature,
                infer,
                "25: a temperature takes K, °C or °F",
            ),
            (
                "3 X",
                QuantityInputKind::TemperatureDelta,
                infer,
                "3 X: a temperature difference takes K, °C or °F",
            ),
            (
                "90",
                QuantityInputKind::Angle,
                infer,
                "90: an angle takes ° or rad",
            ),
            (
                "10q",
                QuantityInputKind::EngineeringScalar,
                infer,
                "'10q' ends in 'q', which is not a unit; use f, p, n, u, m, k, Meg, G or T.",
            ),
        ] {
            let refused =
                parse_ui_quantity(text, kind, policy, UiNumberLocale::default()).expect_err(text);
            assert_eq!(refused.to_string(), said, "{text} in a {kind:?} field");
        }
    }

    #[test]
    fn typed_scalars_tell_mega_milli_and_mil_apart() {
        let policy = QuantityPresentationPolicy::default();
        let parse = |text| {
            parse_ui_quantity(
                text,
                QuantityInputKind::EngineeringScalar,
                policy,
                UiNumberLocale::default(),
            )
        };
        assert_eq!(parse("10Meg").unwrap(), 10e6);
        assert_eq!(parse("10m").unwrap(), 10e-3);
        assert_eq!(parse("10mil").unwrap(), 254e-6);
        assert_eq!(parse("10M").unwrap(), 10e6);
    }

    #[test]
    fn inference_is_quantity_scoped_and_never_changes_deck_parsing() {
        let policy = QuantityPresentationPolicy {
            time_frequency_input: TimeFrequencyInput::InferFromFieldQuantity,
            ..QuantityPresentationPolicy::default()
        };
        assert_eq!(
            parse_ui_quantity(
                "2.5",
                QuantityInputKind::Frequency,
                policy,
                UiNumberLocale::default()
            )
            .unwrap(),
            2.5
        );
        assert_eq!(
            parse_ui_quantity(
                "2.5",
                QuantityInputKind::Time,
                policy,
                UiNumberLocale::default()
            )
            .unwrap(),
            2.5
        );
    }

    #[test]
    fn classic_suffix_compatibility_keeps_m_as_milli() {
        let policy = QuantityPresentationPolicy {
            engineering_suffixes: EngineeringSuffixPolicy::ClassicSpiceCompatibility,
            ..QuantityPresentationPolicy::default()
        };
        assert_eq!(
            parse_ui_quantity(
                "1Ms",
                QuantityInputKind::Time,
                policy,
                UiNumberLocale::default()
            )
            .unwrap(),
            1e-3
        );
        assert_eq!(
            parse_ui_quantity(
                "1MeGs",
                QuantityInputKind::Time,
                policy,
                UiNumberLocale::default()
            )
            .unwrap(),
            1e6
        );
    }

    /// A bare `M` typed in a field is mega and `m` milli, in a frequency as in
    /// a value; a time refuses the `M`, and SPICE's spelling, where the reader
    /// chose it, reads both as milli.
    #[test]
    fn a_typed_m_is_mega_and_a_small_m_milli() {
        let read = |text, kind, suffixes| {
            let policy = QuantityPresentationPolicy {
                engineering_suffixes: suffixes,
                ..QuantityPresentationPolicy::default()
            };
            parse_ui_quantity(text, kind, policy, UiNumberLocale::default())
        };
        let ours = EngineeringSuffixPolicy::StrictRspice;
        let spice = EngineeringSuffixPolicy::ClassicSpiceCompatibility;
        for kind in [
            QuantityInputKind::EngineeringScalar,
            QuantityInputKind::Frequency,
        ] {
            assert_eq!(read("10M", kind, ours), Ok(1e7), "{kind:?}");
            assert_eq!(read("10m", kind, ours), Ok(1e-2), "{kind:?}");
            assert_eq!(read("10M", kind, spice), Ok(1e-2), "{kind:?}");
        }
        assert_eq!(read("10M", QuantityInputKind::Time, spice), Ok(1e-2));
        assert!(matches!(
            read("10M", QuantityInputKind::Time, ours),
            Err(QuantityInputError::TwoReadings(_))
        ));
    }

    /// SPICE spelling is the engine's: `MHz` is megahertz whatever its case,
    /// and the field's unit may be typed in any case, as a deck would have it.
    #[test]
    fn spice_spelling_reads_prefix_and_unit_the_way_the_engine_does() {
        let policy = QuantityPresentationPolicy {
            engineering_suffixes: EngineeringSuffixPolicy::ClassicSpiceCompatibility,
            ..QuantityPresentationPolicy::default()
        };
        let parse = |text, kind| parse_ui_quantity(text, kind, policy, UiNumberLocale::default());
        assert_eq!(parse("10MHz", QuantityInputKind::Frequency), Ok(10e6));
        assert_eq!(parse("10mhz", QuantityInputKind::Frequency), Ok(10e6));
        assert_eq!(parse("10KHZ", QuantityInputKind::Frequency), Ok(10e3));
        assert_eq!(parse("10MegHz", QuantityInputKind::Frequency), Ok(10e6));
        assert_eq!(parse("1MS", QuantityInputKind::Time), Ok(1e-3));
        assert_eq!(
            parse("2pF", QuantityInputKind::EngineeringScalar),
            Ok(2e-12)
        );
        assert_eq!(parse("1X", QuantityInputKind::EngineeringScalar), Ok(1e6));
        assert!(parse("1kOhm", QuantityInputKind::EngineeringScalar).is_err());
    }

    /// Strict spelling is case-sensitive, and refuses the spellings the engine
    /// would read as another value instead of reading them its own way.
    #[test]
    fn strict_spelling_refuses_what_the_engine_reads_as_another_value() {
        let policy = QuantityPresentationPolicy::default();
        let parse = |text, kind| parse_ui_quantity(text, kind, policy, UiNumberLocale::default());
        assert_eq!(parse("10MHz", QuantityInputKind::Frequency), Ok(10e6));
        for (text, kind, spelling) in [
            ("1mHz", QuantityInputKind::Frequency, "mHz"),
            ("1Ms", QuantityInputKind::Time, "Ms"),
            ("1Mrad/s", QuantityInputKind::Frequency, "Mrad/s"),
        ] {
            assert_eq!(
                parse(text, kind),
                Err(QuantityInputError::SpiceReadsDifferently(
                    spelling.to_owned()
                )),
                "{text}"
            );
        }
    }

    /// Atto left every reader in the toolchain, this one included. `a` is a
    /// unit letter, not a decade, so a prefix position holding it is an
    /// unknown prefix under both policies rather than 1e-18.
    #[test]
    fn no_policy_reads_a_as_atto_any_more() {
        for suffixes in [
            EngineeringSuffixPolicy::StrictRspice,
            EngineeringSuffixPolicy::ClassicSpiceCompatibility,
        ] {
            let policy = QuantityPresentationPolicy {
                engineering_suffixes: suffixes,
                ..QuantityPresentationPolicy::default()
            };
            for (text, kind) in [
                ("1a", QuantityInputKind::EngineeringScalar),
                ("1as", QuantityInputKind::Time),
                ("1aHz", QuantityInputKind::Frequency),
            ] {
                assert!(
                    matches!(
                        parse_ui_quantity(text, kind, policy, UiNumberLocale::default()),
                        Err(QuantityInputError::UnknownEngineeringPrefix { prefix, .. }) if prefix == "a"
                    ),
                    "{text} under {suffixes:?} must not resolve an atto decade"
                );
            }
        }
    }

    #[test]
    fn platform_supplies_locale_decimal_mark_without_a_baked_locale_fixture() {
        let policy = QuantityPresentationPolicy::default();
        assert_eq!(
            parse_ui_quantity(
                "1,5 kHz",
                QuantityInputKind::Frequency,
                policy,
                UiNumberLocale {
                    decimal_separator: Some(','),
                },
            )
            .unwrap(),
            1_500.0
        );

        let period_policy = QuantityPresentationPolicy {
            decimal_separator_input: DecimalSeparatorInput::PeriodEverywhere,
            ..policy
        };
        assert!(matches!(
            parse_ui_quantity(
                "1,5 kHz",
                QuantityInputKind::Frequency,
                period_policy,
                UiNumberLocale {
                    decimal_separator: Some(','),
                },
            ),
            Err(QuantityInputError::DecimalComma { .. })
        ));
    }

    #[test]
    fn temperature_and_angle_parse_to_si_base_units() {
        let policy = QuantityPresentationPolicy::default();
        assert!(
            (parse_ui_quantity(
                "26.85 °C",
                QuantityInputKind::Temperature,
                policy,
                UiNumberLocale::default(),
            )
            .unwrap()
                - 300.0)
                .abs()
                < 1e-12
        );
        assert_eq!(
            parse_ui_quantity(
                "18 °F",
                QuantityInputKind::TemperatureDelta,
                policy,
                UiNumberLocale::default(),
            )
            .unwrap(),
            10.0
        );
        assert!(
            (parse_ui_quantity(
                "180°",
                QuantityInputKind::Angle,
                policy,
                UiNumberLocale::default(),
            )
            .unwrap()
                - std::f64::consts::PI)
                .abs()
                < 1e-12
        );
    }

    /// A typed prefix moves the decimal exponent, so a field holds the double
    /// nearest what was typed: multiplying the mantissa by the prefix rounds
    /// twice, and a copied value pasted back was then not the one copied.
    #[test]
    fn a_prefixed_field_value_is_the_double_nearest_what_was_typed() {
        let policy = QuantityPresentationPolicy::default();
        let mut misses = Vec::new();
        for exponent in -12..=12 {
            for mantissa in [1.234_567_890_123_456_7, 3.2, 8.738_147_087_027_245] {
                let value: f64 = mantissa * 10_f64.powi(exponent);
                let written = format!("{value:e}");
                let (digits, power) = written.split_once('e').expect("an exponent");
                let power: i32 = power.parse().expect("an integer exponent");
                for (prefix, decade) in [("n", -9), ("u", -6), ("m", -3), ("k", 3)] {
                    let typed = format!("{digits}e{}{prefix}", power - decade);
                    let mut fields = vec![
                        (typed.clone(), QuantityInputKind::EngineeringScalar),
                        (format!("{typed}s"), QuantityInputKind::Time),
                    ];
                    // `mHz` is refused: the engine reads it as megahertz.
                    if prefix != "m" {
                        fields.push((format!("{typed}Hz"), QuantityInputKind::Frequency));
                    }
                    for (text, kind) in fields {
                        let parsed =
                            parse_ui_quantity(&text, kind, policy, UiNumberLocale::default())
                                .expect("a prefixed quantity");
                        if parsed.to_bits() != value.to_bits() {
                            misses.push(format!("{text} read as {parsed:e}, not {value:e}"));
                        }
                    }
                }
            }
        }
        assert!(
            misses.is_empty(),
            "{} misses, the first {:?}",
            misses.len(),
            misses.first()
        );
    }
}
