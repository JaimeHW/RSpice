//! What a quantity field of an analysis form makes of what was typed: a
//! spelling the deck already reads stays, a number written another way becomes
//! the same number as the deck reads it, and text it cannot read is refused.
//!
//! The edits driven through a real route are among the simulate feature's
//! whole-application tests.

use super::super::analysis_form::read_typed_quantity;
use crate::quantity::{QuantityPresentationPolicy, StatedUnit, UiNumberLocale};
use rspice_vocabulary::quantity::TimeFrequencyInput;

fn read(text: &str, unit: StatedUnit<'static>) -> Result<Option<String>, String> {
    read_typed_quantity(
        text,
        unit,
        QuantityPresentationPolicy::default(),
        UiNumberLocale::default(),
    )
}

/// What the deck reads as typed is the reader's own spelling, and an empty
/// field and `auto` leave the quantity to the analysis.
#[test]
fn a_spelling_the_deck_already_reads_stays() {
    for text in ["1e-3", "0.25", "2500u", "10n", "", "auto"] {
        assert_eq!(read(text, StatedUnit::of("s")), Ok(None), "{text:?}");
    }
    assert_eq!(read("10Meg", StatedUnit::of("Hz")), Ok(None));
}

/// The number typed is the number written, to its last digit.
#[test]
fn a_number_the_deck_cannot_read_is_written_without_rounding() {
    let seconds = StatedUnit::of("s");
    let hertz = StatedUnit::of("Hz");
    let celsius = StatedUnit::of("\u{b0}C");
    for (text, unit, written) in [
        ("1.23456 ms", seconds, "1.23456m"),
        ("10 us", seconds, "10u"),
        ("1575.42 MHz", hertz, "1.57542G"),
        ("2.45678 GHz", hertz, "2.45678G"),
        ("13.56789 MHz", hertz, "13.56789Meg"),
        ("0.5 Hz", hertz, "0.5"),
        ("0.000001 kHz", hertz, "0.001"),
        ("300 K", celsius, "26.85"),
        ("77 \u{b0}F", celsius, "25"),
        ("27 \u{b0}C", StatedUnit::of("K"), "300.15"),
        ("9 \u{b0}F", StatedUnit::difference_in("\u{b0}C"), "5"),
    ] {
        assert_eq!(read(text, unit), Ok(Some(written.to_owned())), "{text}");
        assert_eq!(read(written, unit), Ok(None), "{written} reads back");
    }
    let comma = read_typed_quantity(
        "2,45678G",
        hertz,
        QuantityPresentationPolicy::default(),
        UiNumberLocale {
            decimal_separator: Some(','),
        },
    );
    assert_eq!(comma, Ok(Some("2.45678G".to_owned())));
}

/// Text that could mean two frequencies, or no number, is refused with what
/// to write, and so is a bare time where the preference asks for units.
#[test]
fn text_that_does_not_read_is_refused_with_what_to_write() {
    let hertz = StatedUnit::of("Hz");
    assert_eq!(
        read("100M", hertz),
        Err("100M: write 100 MHz or 0.1 Hz".to_owned())
    );
    assert!(read("banana", StatedUnit::of("s")).is_err());
    assert!(read("-300", StatedUnit::of("\u{b0}C")).is_err());
    let strict = QuantityPresentationPolicy {
        time_frequency_input: TimeFrequencyInput::StrictUnitsRequired,
        ..QuantityPresentationPolicy::default()
    };
    let bare = read_typed_quantity("5", StatedUnit::of("s"), strict, UiNumberLocale::default());
    assert_eq!(bare, Err("5: a time takes s, ms, us, ns or ps".to_owned()));
}
