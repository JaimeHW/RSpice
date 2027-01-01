//! The number or the expression typed in a field that is written into a netlist.
//!
//! Every such field reads its text here, so one spelling is one number on every page: `10 k`,
//! `10kΩ` and `10 kohm` are ten thousand, `4k7` is 4700 and `1M` is a million. What the field
//! stores is the netlist's spelling of it, with a decimal point and without a unit.

use super::engineering::parse_engineering_value;
use super::parse::{decimal_mark, numeric_prefix_len, spice_suffix_scale};
use super::{
    EngineeringSuffixPolicy, QuantityInputError, QuantityInputKind, QuantityPresentationPolicy,
    StatedUnit, UiNumberLocale,
};

/// The scales a stored number is written with, the plain one first.
const DECK_SCALES: [&str; 10] = ["", "k", "Meg", "m", "u", "n", "p", "f", "G", "T"];

/// The units a number may carry in a field that states none.
const KNOWN_UNITS: [&str; 10] = ["Ω", "Hz", "°C", "dB", "V", "A", "F", "H", "W", "s"];

impl StatedUnit<'_> {
    /// `typed` as a netlist and every stored value spell it: a number of this unit, written with
    /// or without it, or an expression. Empty text stays empty.
    ///
    /// # Errors
    ///
    /// Why the text is no number, where it is one that cannot be read, or can be read in two
    /// ways. An expression is not checked here.
    pub fn deck_text(
        self,
        typed: &str,
        policy: QuantityPresentationPolicy,
        locale: UiNumberLocale,
    ) -> Result<String, QuantityInputError> {
        let text = typed.trim();
        if text.is_empty() {
            return Ok(String::new());
        }
        let pointed = with_points(text, policy, locale)?;
        if !is_number(&pointed) {
            return Ok(policy.deck_spelling(&pointed));
        }
        // Without its unit a number is read as it is stored, so a stored one reads as itself.
        let read = self.read(&pointed, policy, UiNumberLocale::default());
        let value = match read {
            Ok(value) => value,
            // Letters the simulator reads as a scale are taken as it takes them.
            Err(QuantityInputError::UnknownEngineeringPrefix { .. })
                if reads_in_a_deck(&pointed) =>
            {
                return Ok(policy.deck_spelling(&unspaced(&pointed)));
            }
            Err(error) => return Err(error),
        };
        // A part's marking has the digits that are kept in two pieces: those of `0R1` are 0.1.
        let number = part_code_spelling(&pointed, self.unit()).unwrap_or(pointed);
        let digits = &number[..numeric_prefix_len(&number)];
        Ok(DECK_SCALES
            .iter()
            .map(|scale| format!("{digits}{scale}"))
            .find(|written| parse_engineering_value(written) == Ok(value))
            .unwrap_or_else(|| self.stored(value)))
    }
}

/// `text` with a point for its decimal mark. A comma inside brackets separates arguments, and
/// one between two digits outside them is a decimal comma, where that is the mark in force.
fn with_points(
    text: &str,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<String, QuantityInputError> {
    let mark = decimal_mark(policy, locale)?;
    let text = text.replace('\u{2212}', "-");
    let characters: Vec<char> = text.chars().collect();
    let digit = |at: Option<usize>| {
        at.and_then(|at| characters.get(at))
            .is_some_and(char::is_ascii_digit)
    };
    let mut depth = 0_usize;
    let mut commas = 0_usize;
    let mut pointed = String::with_capacity(text.len());
    for (at, &character) in characters.iter().enumerate() {
        match character {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        let decimal =
            character == ',' && depth == 0 && digit(at.checked_sub(1)) && digit(Some(at + 1));
        commas += usize::from(decimal);
        pointed.push(if decimal { '.' } else { character });
    }
    if commas == 0 {
        return Ok(pointed);
    }
    if is_number(&text.replace(',', "")) && (commas > 1 || text.contains('.')) {
        return Err(QuantityInputError::AmbiguousDecimalSeparator);
    }
    if mark == ',' {
        return Ok(pointed);
    }
    Err(QuantityInputError::DecimalComma { pointed })
}

/// Whether `text`, its decimal mark a point, is one number with a unit or a scale after it, or
/// tries to be, and no expression: `10 kΩ`, `4k7`, `10 parsecs`.
fn is_number(text: &str) -> bool {
    let digits = numeric_prefix_len(text);
    let after = text[digits..].trim();
    digits > 0
        && (after == "%"
            || after == "rad/s"
            || after
                .strip_prefix('°')
                .unwrap_or(after)
                .chars()
                .all(|c| c.is_alphanumeric() || c == ' '))
}

/// Whether the simulator reads the whole of `number` as one, the space before its letters left
/// out.
fn reads_in_a_deck(number: &str) -> bool {
    let suffix = number[numeric_prefix_len(number)..].trim();
    spice_suffix_scale(suffix).1 == suffix.chars().count()
}

fn unspaced(number: &str) -> String {
    number.chars().filter(|c| !c.is_whitespace()).collect()
}

/// A number written in the way a part is marked, `4k7` or `4k7Ω`, as `4.7k` with the unit it
/// carries. `4R7` is 4.7 where `unit` is that of a resistance. `None` for any other text.
#[must_use]
pub fn part_code_spelling(text: &str, unit: &str) -> Option<String> {
    let text = text.trim();
    let (index, letter) = text.char_indices().find(|(_, c)| !c.is_ascii_digit())?;
    let whole = &text[..index];
    let rest = &text[index + letter.len_utf8()..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let (fraction, after) = rest.split_at(end);
    if whole.is_empty() || fraction.is_empty() || !after.trim().chars().all(char::is_alphabetic) {
        return None;
    }
    let scale = match letter {
        'R' | 'r' if is_resistance(unit) => "",
        'p' | 'n' | 'u' | 'm' | 'k' | 'M' | 'G' | 'T' => &text[index..index + 1],
        'K' => "k",
        '\u{b5}' | '\u{3bc}' => "u",
        _ => return None,
    };
    Some(format!("{whole}.{fraction}{scale}{}", after.trim()))
}

/// The unit `text` ends in, of those a field that states none takes, with what stands before it.
/// An `F` after a bare number is left, since the simulator reads femto there.
pub(super) fn known_unit(text: &str) -> Option<&'static str> {
    KNOWN_UNITS.into_iter().find(|unit| {
        without_name(text, unit).is_some_and(|number| {
            let scale = number[numeric_prefix_len(number)..].trim();
            scale.chars().count() <= 3 && !(*unit == "F" && scale.is_empty())
        })
    })
}

/// `text` without the name of `unit` at its end, in any of the ways one writes it.
pub(super) fn without_name<'a>(text: &'a str, unit: &str) -> Option<&'a str> {
    let names: &[&str] = match unit {
        _ if is_resistance(unit) => &["\u{3a9}", "\u{2126}", "ohms", "ohm"],
        "V" => &["V", "v"],
        "A" => &["A", "a"],
        "H" => &["H", "h"],
        _ => return text.strip_suffix(unit).filter(|_| !unit.is_empty()),
    };
    names.iter().find_map(|name| {
        let split = text.len().checked_sub(name.len())?;
        let same = text.is_char_boundary(split)
            && if name.len() > 2 {
                text[split..].eq_ignore_ascii_case(name)
            } else {
                text[split..] == **name
            };
        same.then(|| &text[..split])
    })
}

fn is_resistance(unit: &str) -> bool {
    matches!(unit, "\u{3a9}" | "\u{2126}")
        || unit.eq_ignore_ascii_case("ohm")
        || unit.eq_ignore_ascii_case("ohms")
}

/// The refusal of `number` followed by a bare `M` in a field of time, where it is neither the
/// millisecond nor the million seconds it can be taken for.
pub(super) fn million_seconds(number: &str) -> QuantityInputError {
    let (seconds, milli) = if number.trim_start_matches(['+', '-']) == "1" {
        ("a million seconds".to_owned(), "a millisecond".to_owned())
    } else {
        (
            format!("{number} million seconds"),
            format!("{number} milliseconds"),
        )
    };
    QuantityInputError::TwoReadings(format!(
        "{number}M is {seconds}. Write {number}m for {milli}, or {number}Meg if you mean it."
    ))
}

/// The refusal of `number` followed by a bare `F` in a field in farads.
pub(super) fn farad_or_femto(number: &str) -> QuantityInputError {
    QuantityInputError::TwoReadings(format!(
        "{number}F is {number} femtofarad in a netlist. Write {number} for farads, or {number}f \
         for femtofarads."
    ))
}

/// Whether a bare `M` typed in a field of `kind` can be taken for two times.
pub(super) fn is_million_seconds(
    kind: QuantityInputKind,
    suffix: &str,
    policy: QuantityPresentationPolicy,
) -> bool {
    kind == QuantityInputKind::Time
        && suffix == "M"
        && policy.engineering_suffixes == EngineeringSuffixPolicy::StrictRspice
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quantity::DecimalSeparatorInput;

    const COMMA: UiNumberLocale = UiNumberLocale {
        decimal_separator: Some(','),
    };

    fn read(text: &str, unit: &str) -> Result<String, String> {
        StatedUnit::of(unit)
            .deck_text(text, Default::default(), Default::default())
            .map_err(|error| error.to_string())
    }

    /// One table for every field: what is typed, in a field of which unit, and what is stored.
    #[test]
    fn a_typed_number_is_stored_as_a_netlist_spells_it() {
        for (text, unit, stored) in [
            ("10 k", "Ω", "10k"),
            ("10 kΩ", "Ω", "10k"),
            ("10k ohm", "Ω", "10k"),
            ("10 kOhms", "Ω", "10k"),
            ("10 K", "Ω", "10K"),
            ("1MΩ", "Ω", "1Meg"),
            ("4k7", "Ω", "4.7k"),
            ("4k7 Ω", "Ω", "4.7k"),
            ("4R7", "Ω", "4.7"),
            ("0R1", "Ω", "0.1"),
            ("0k47", "Ω", "0.47k"),
            ("3.3 V", "V", "3.3"),
            ("3.3v", "V", "3.3"),
            ("3300 mV", "V", "3300m"),
            ("4.7 nF", "F", "4.7n"),
            ("2n2", "F", "2.2n"),
            ("4µ7", "F", "4.7u"),
            ("1e-12F", "F", "1e-12"),
            ("10 uH", "H", "10u"),
            ("3pA", "A", "3p"),
            ("10 MHz", "Hz", "10Meg"),
            ("10M", "Hz", "10Meg"),
            ("4k7", "Hz", "4.7k"),
            ("10 ns", "s", "10n"),
            ("10n", "s", "10n"),
            ("1Meg", "s", "1Meg"),
            ("300 K", "°C", "26.85"),
            ("27 °C", "°C", "27"),
            ("27", "°C", "27"),
            ("5 %", "%", "5"),
            // A field that states no unit takes any.
            ("10 k", "", "10k"),
            ("1M", "", "1Meg"),
            ("1kohm", "", "1k"),
            ("1.8 V", "", "1.8"),
            ("10 MHz", "", "10Meg"),
            ("100 nF", "", "100n"),
            ("10f", "", "10f"),
            ("0", "V", "0"),
            ("\u{2212}40", "°C", "-40"),
            ("1000", "Ω", "1000"),
            ("1.50u", "s", "1.50u"),
            ("", "V", ""),
        ] {
            assert_eq!(read(text, unit), Ok(stored.to_owned()), "{text} in {unit}");
        }
    }

    #[test]
    fn a_typed_expression_goes_on_as_one() {
        for (text, stored) in [
            ("vdd/2", "vdd/2"),
            ("{5/f0}", "{5/f0}"),
            ("5/f0", "5/f0"),
            ("2*1M", "2*1Meg"),
            ("max(1,2)", "max(1,2)"),
            ("tstop", "tstop"),
        ] {
            assert_eq!(read(text, "V"), Ok(stored.to_owned()), "{text}");
        }
    }

    #[test]
    fn a_number_that_reads_in_two_ways_is_refused_with_both() {
        for (text, unit, said) in [
            (
                "1M",
                "s",
                "1M is a million seconds. Write 1m for a millisecond, or 1Meg if you mean it.",
            ),
            (
                "2.5 M",
                "s",
                "2.5M is 2.5 million seconds. Write 2.5m for 2.5 milliseconds, or 2.5Meg if you \
                 mean it.",
            ),
            (
                "10F",
                "F",
                "10F is 10 femtofarad in a netlist. Write 10 for farads, or 10f for femtofarads.",
            ),
            ("3,3k", "Ω", "Decimals take a point: 3.3k."),
            ("3,3*2", "V", "Decimals take a point: 3.3*2."),
        ] {
            assert_eq!(read(text, unit), Err(said.to_owned()), "{text} in {unit}");
        }
        assert!(read("4R7", "F").is_err());
        assert!(read("10 parsecs", "").is_err());
        assert!(read("5 V", "s").is_err());
    }

    /// The decimal mark in force is the caller's: the computer's, or a point where the reader
    /// chose one.
    #[test]
    fn a_decimal_comma_is_read_where_it_is_the_mark_in_force() {
        let policy = QuantityPresentationPolicy::default();
        let typed = |text, policy| {
            StatedUnit::of("Ω")
                .deck_text(text, policy, COMMA)
                .map_err(|error| error.to_string())
        };
        assert_eq!(typed("3,3k", policy), Ok("3.3k".to_owned()));
        assert_eq!(typed("3.3 kΩ", policy), Ok("3.3k".to_owned()));
        assert_eq!(typed("1,5*max(2,3)", policy), Ok("1.5*max(2,3)".to_owned()));
        assert!(typed("1.000,5", policy).is_err());
        let points = QuantityPresentationPolicy {
            decimal_separator_input: DecimalSeparatorInput::PeriodEverywhere,
            ..policy
        };
        assert_eq!(
            typed("3,3k", points),
            Err("Decimals take a point: 3.3k.".to_owned())
        );
    }
}
