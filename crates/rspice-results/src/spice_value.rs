//! Canonical parser for scalar SPICE values shared by plan and execution code.
//!
//! Every field this reads is compiled into a deck, so a suffix has to mean
//! here exactly what it means there. The scale comes from
//! [`rspice_core::netlist::lexer::spice_suffix_scale`] — the engine's own
//! table, not a second copy of it — because a second copy is how `1A` came to
//! be one ampere to the interactive parser and 1e-18 seconds to this one.
//!
//! One owner has two consequences. This parser now accepts what a deck
//! accepts: unit letters after the scale (`1ns`, `10kHz`, `2.2uF`), bare units
//! (`5V`, `1A`, `2.5s`), `mil`, and the Xyce `X`. And it refuses what a deck
//! refuses, which includes the spelled-out scale words no deck reader has ever
//! had: `1micro` is a rejection here rather than the 1e-3 the engine would
//! actually read out of it, and `1milli` rather than 25.4e-6 for `MIL`.

use std::fmt;

use rspice_core::netlist::lexer::{parse_spice_value_complete, spice_suffix_scale};
use rspice_vocabulary::quantity::{
    QuantityInputError, QuantityInputKind, QuantityPresentationPolicy, UiNumberLocale,
    parse_ui_quantity,
};

/// Why a typed value does not read as a number.
///
/// Each kind says, as the words that follow a field's name, what to do about
/// it: "stop time: enter a value." A form that draws the line under the field
/// drops the name and opens with a capital; a row, with no field above it,
/// keeps the name. A reader that words its own headline matches the kind,
/// never these words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpiceValueError {
    /// Nothing was typed.
    Empty,
    /// What was typed is not a number, as it was typed.
    NotANumber(String),
    /// A number that ends in letters that are not a unit: what was typed, and
    /// the letters after the number.
    UnknownUnit { typed: String, unit: String },
    /// A number too large to hold.
    TooLarge,
    /// A frequency whose scale could mean two things, and how to write each.
    AmbiguousScale(String),
}

impl fmt::Display for SpiceValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("enter a value."),
            Self::NotANumber(typed) => write!(f, "'{typed}' is not a number."),
            Self::UnknownUnit { typed, unit } => write!(
                f,
                "'{typed}' ends in '{unit}', which is not a unit; use f, p, n, u, m, k, meg, g or t."
            ),
            Self::TooLarge => f.write_str("the value is too large."),
            Self::AmbiguousScale(ways) => f.write_str(ways),
        }
    }
}

impl std::error::Error for SpiceValueError {}

/// `value`, read from `typed`, if it is a number a run can hold.
fn finite(typed: &str, value: f64) -> Result<f64, SpiceValueError> {
    if value.is_finite() {
        Ok(value)
    } else if value.is_nan() {
        Err(SpiceValueError::NotANumber(typed.to_owned()))
    } else {
        Err(SpiceValueError::TooLarge)
    }
}

pub fn parse_spice_value_checked(s: &str) -> Result<f64, SpiceValueError> {
    let s = s.trim();
    if s.is_empty() {
        return Err(SpiceValueError::Empty);
    }
    let not_a_number = || SpiceValueError::NotANumber(s.to_owned());

    if let Ok(v) = s.parse::<f64>() {
        return finite(s, v);
    }

    let mut num_end = 0;
    for (i, c) in s.char_indices() {
        if c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e' || c == 'E' {
            num_end = i + c.len_utf8();
        } else {
            break;
        }
    }

    if num_end == 0 || num_end == s.len() && s.parse::<f64>().is_err() {
        return Err(not_a_number());
    }

    let (num_str, suffix) = s.split_at(num_end);
    num_str.parse::<f64>().map_err(|_| not_a_number())?;
    // A space splits the token in two, as a deck would read it: `1 k` is not
    // one number with a unit, and a unit list naming k would not help.
    if suffix.starts_with(char::is_whitespace) {
        return Err(not_a_number());
    }

    // The engine's reader consumes the suffix it knows and stops. What it
    // leaves behind is not a unit this boundary may quietly ignore, because a
    // deck would tokenize the remainder separately: `1wat` has to stay a
    // rejection rather than becoming a bare `1`.
    let (_, consumed) = spice_suffix_scale(suffix);
    let consumed_bytes: usize = suffix.chars().take(consumed).map(char::len_utf8).sum();
    if consumed_bytes != suffix.len() {
        return Err(SpiceValueError::UnknownUnit {
            typed: s.to_owned(),
            unit: suffix.to_owned(),
        });
    }

    // The number is the engine's own reading of the whole token, so a scale
    // names the decimal it writes (`10u` is 10e-6, not the double nearest 10
    // times the double nearest 1e-6) exactly as it does in a deck.
    let value = parse_spice_value_complete(s).map_err(|_| not_a_number())?;
    finite(s, value)
}

/// [`parse_spice_value_checked`] for a frequency a form holds. A deck reads
/// `10M` as ten millihertz where the reader most often means megahertz, so
/// it is refused with the two ways to write it.
pub fn parse_frequency_checked(s: &str) -> Result<f64, SpiceValueError> {
    let typed = parse_ui_quantity(
        s,
        QuantityInputKind::Frequency,
        QuantityPresentationPolicy::default(),
        UiNumberLocale::default(),
    );
    match typed {
        Err(error @ QuantityInputError::AmbiguousScale { .. }) => {
            Err(SpiceValueError::AmbiguousScale(error.to_string()))
        }
        _ => parse_spice_value_checked(s),
    }
}

/// [`parse_spice_value_checked`] with its refusal in words: the number hook
/// the calculator's parser takes, which states the refusal at the place in
/// the expression it stopped.
pub fn parse_spice_literal(s: &str) -> Result<f64, String> {
    parse_spice_value_checked(s).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::{SpiceValueError, parse_frequency_checked, parse_spice_value_checked};

    #[test]
    fn parses_scientific_notation_and_spice_suffixes_without_non_finite_values() {
        assert_eq!(parse_spice_value_checked("1e-6").unwrap(), 1.0e-6);
        assert_eq!(parse_spice_value_checked("10n").unwrap(), 10.0e-9);
        assert_eq!(parse_spice_value_checked("10u").unwrap(), 10e-6);
        assert!(parse_spice_value_checked("NaN").is_err());
        assert!(parse_spice_value_checked("1wat").is_err());
    }

    /// A frequency is read as a deck reads it, but for a bare `M`, which is
    /// refused with both ways to write it.
    #[test]
    fn a_frequency_with_a_bare_m_is_refused_with_both_spellings() {
        for (typed, hertz) in [("10Meg", 1e7), ("10MHz", 1e7), ("1.57542G", 1.57542e9)] {
            assert_eq!(parse_frequency_checked(typed), Ok(hertz), "{typed}");
        }
        for typed in ["100M", "100m"] {
            let refusal = parse_frequency_checked(typed).unwrap_err().to_string();
            assert_eq!(refusal, format!("{typed}: write 100 MHz or 0.1 Hz"));
        }
        assert_eq!(parse_frequency_checked(""), Err(SpiceValueError::Empty));
    }

    /// Nothing typed asks for a value.
    #[test]
    fn an_empty_value_asks_for_one() {
        for typed in ["", "   "] {
            let error = parse_spice_value_checked(typed).unwrap_err();
            assert_eq!(error, SpiceValueError::Empty, "{typed:?}");
            assert_eq!(error.to_string(), "enter a value.");
        }
    }

    /// Text that is no number says so in what was typed, and so does NaN,
    /// which is not one either; a space inside a number splits it.
    #[test]
    fn text_that_is_no_number_is_named_as_typed() {
        for typed in ["abc", "1.2.3", "1e", "-", "NaN", "1 k"] {
            assert_eq!(
                parse_spice_value_checked(typed),
                Err(SpiceValueError::NotANumber(typed.to_owned())),
                "{typed}"
            );
        }
        assert_eq!(
            parse_spice_value_checked(" abc ").unwrap_err().to_string(),
            "'abc' is not a number."
        );
    }

    /// A number that ends in letters no unit begins with names them and the
    /// units it can end in.
    #[test]
    fn a_number_ending_in_no_unit_names_the_letters_and_the_units() {
        let error = parse_spice_value_checked("1q").unwrap_err();
        assert_eq!(
            error,
            SpiceValueError::UnknownUnit {
                typed: "1q".to_owned(),
                unit: "q".to_owned(),
            }
        );
        assert_eq!(
            error.to_string(),
            "'1q' ends in 'q', which is not a unit; use f, p, n, u, m, k, meg, g or t."
        );
        assert!(matches!(
            parse_spice_value_checked("1wat"),
            Err(SpiceValueError::UnknownUnit { unit, .. }) if unit == "wat"
        ));
    }

    /// A number past what a double holds, written out or reached through a
    /// scale, is too large.
    #[test]
    fn a_number_past_what_is_held_is_too_large() {
        for typed in ["1e999", "-1e999", "inf", "1e300t"] {
            assert_eq!(
                parse_spice_value_checked(typed),
                Err(SpiceValueError::TooLarge),
                "{typed}"
            );
        }
        assert_eq!(
            SpiceValueError::TooLarge.to_string(),
            "the value is too large."
        );
    }

    /// Every spelling the two numeric surfaces of a simulation field are asked
    /// to read: the ones a deck carries, the ones a UI convenience added, and
    /// the ones that have to stay rejections.
    const CORPUS: &[&str] = &[
        "1e-6", "10n", "1k", "3.3meg", "2.2u", "1m", "1t", "1g", "1p", "1f", "-4.7k", "1kilo",
        "1micro", "1milli", "1nano", "1pico", "1femto", "1tera", "1", "5V", "1ns", "1a", "1A",
        "1atto", "1wat", "NaN", "1k5", "", "1gig", "1mil", "10kHz", "2.2uF", "1MHz",
    ];

    /// This parser and the interactive
    /// [`rspice_vocabulary::quantity::parse_engineering_value`] read the same fields of
    /// the same design — a stop time, a source amplitude — so where both
    /// accept a spelling they have to agree on the number.
    ///
    /// Atto is gone from both, so `1a`, `1A` and `1atto` no longer disagree:
    /// with unit letters after a scale factor accepted, `A` is amperes, and a
    /// transient stop time typed `1A` is one second on both paths rather than
    /// 1e-18 on this one.
    ///
    /// The word forms (`1micro`, `1kilo`, …) no longer parse here at all. No
    /// deck reader has them, and the engine reads `micro` as milli and `milli`
    /// as mil, so accepting them would be accepting a value the run would not
    /// honour. They are refused rather than silently rescaled, which is why
    /// they reach neither side of this comparison.
    ///
    /// Both parsers live at the bottom of the dependency graph; this corpus
    /// checks their shared accepted spellings without merging their policies.
    #[test]
    fn the_interactive_parser_agrees_wherever_both_accept_a_spelling() {
        use rspice_vocabulary::quantity::parse_engineering_value;

        for text in CORPUS {
            let (Ok(interactive), Ok(deck)) = (
                parse_engineering_value(text),
                parse_spice_value_checked(text),
            ) else {
                continue;
            };
            assert!(
                (interactive - deck).abs() <= deck.abs() * 1e-12,
                "{text}: the interactive parser reads {interactive}, this one reads {deck}"
            );
        }
    }

    /// The pin behind the one-owner rule: there is no arithmetic between this
    /// parser and the engine's, so every accepted spelling lands on the same
    /// bits the engine would land on reading the same token out of a deck.
    ///
    /// Both directions are checked. The suffix reader is the table this
    /// parser calls; `parse_spice_value_complete` is the whole number path the
    /// deck goes through, and agreeing with it is what makes a typed field and
    /// the netlist it is compiled into the same number.
    #[test]
    fn every_accepted_spelling_is_the_number_the_engine_reads_from_a_deck() {
        use rspice_core::netlist::lexer::{parse_spice_value_complete, spice_suffix_scale};

        let mut accepted = 0;
        for text in CORPUS {
            let Ok(ours) = parse_spice_value_checked(text) else {
                continue;
            };
            accepted += 1;

            let trimmed = text.trim();
            let split = trimmed
                .char_indices()
                .find(|&(_, c)| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
                .map_or(trimmed.len(), |(index, _)| index);
            let (mantissa, suffix) = trimmed.split_at(split);
            // The product of two rounded doubles may sit a unit in the last
            // place from the decimal the token writes, which is what is read.
            let (multiplier, _) = spice_suffix_scale(suffix);
            let through_core_suffix =
                mantissa.parse::<f64>().expect("a plain mantissa") * multiplier;
            assert!(
                (ours - through_core_suffix).abs() <= f64::EPSILON * ours.abs(),
                "{text}: this parser reads {ours:e}, the core suffix table reads {through_core_suffix:e}"
            );

            let through_core_lexer =
                parse_spice_value_complete(trimmed).expect("the engine reads what this parser did");
            assert_eq!(
                ours.to_bits(),
                through_core_lexer.to_bits(),
                "{text}: this parser reads {ours:e}, a deck reads {through_core_lexer:e}"
            );
        }
        assert!(
            accepted >= 18,
            "the corpus stopped exercising the parser: only {accepted} spellings parsed"
        );
    }
}
