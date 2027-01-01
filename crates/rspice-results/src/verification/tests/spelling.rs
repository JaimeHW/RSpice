//! How a verified number is spelled: no prefix letter ever stands alone.

use crate::verification::{difference_text, format_bound, format_value};

/// A number with no unit takes no SI prefix, and neither does a difference
/// from it; a difference from a value printed without a prefix is printed
/// without one too, and from a prefixed value keeps its prefix.
#[test]
fn a_prefix_never_stands_alone() {
    assert_eq!(format_value(12.6, ""), "12.6");
    assert_eq!(format_value(7.5e-4, ""), "0.00075");
    assert_eq!(format_bound(1.2e-3, ""), "0.0012");
    assert_eq!(difference_text(-0.5, 12.6, ""), "\u{2212}0.5");
    assert_eq!(difference_text(-0.6, 39.4, "dB"), "\u{2212}0.6 dB");
    assert_eq!(difference_text(-0.5, 12.6, "V"), "\u{2212}0.5 V");
    assert_eq!(difference_text(4.0e-5, 1.16e-3, "A"), "+40 \u{b5}A");
    assert_eq!(difference_text(0.0, 1.2e-3, "A"), "0.0 mA");
}

/// A difference smaller than the last digit of its value has digits of its
/// own, on its side; only one that the rounding of the numbers leaves reads
/// as none.
#[test]
fn a_difference_under_the_last_digit_keeps_its_own() {
    assert_eq!(
        difference_text(-3.124e-4, 4.570_312_4, "V"),
        "\u{2212}312.4 \u{b5}V"
    );
    assert_eq!(difference_text(2.0e-4, 4.569_8, "V"), "+200 \u{b5}V");
    assert_eq!(difference_text(-0.004, 39.996, "dB"), "\u{2212}0.004 dB");
    assert_eq!(difference_text(-4.0e-16, 3.3, "V"), "\u{2212}0.0 V");
    assert_eq!(difference_text(-0.0, 3.3, "V"), "\u{2212}0.0 V");
}

/// A difference from a value in degrees stands against its number, as the
/// value does: a margin of 5° under 45°, of a quarter degree over 45.12°.
#[test]
fn a_difference_in_degrees_stands_against_its_number() {
    assert_eq!(format_value(45.0, "\u{b0}"), "45\u{b0}");
    assert_eq!(difference_text(-5.0, 45.0, "\u{b0}"), "\u{2212}5\u{b0}");
    assert_eq!(difference_text(0.25, 45.12, "\u{b0}"), "+0.25\u{b0}");
    assert_eq!(difference_text(0.0, 45.12, "\u{b0}"), "0.00\u{b0}");
}

/// A count is a bare number wherever a verdict states it: its value, a
/// bound of its limit and a difference from it carry no unit word.
#[test]
fn a_count_is_a_bare_number() {
    assert_eq!(format_value(3.0, "count"), "3");
    assert_eq!(format_bound(2.0, "count"), "2");
    assert_eq!(difference_text(1.0, 3.0, "count"), "+1");
    assert_eq!(format_value(0.5, "ratio"), "0.5");
}
