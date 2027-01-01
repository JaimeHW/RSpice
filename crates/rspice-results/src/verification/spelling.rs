//! How a verified number is spelled, wherever a run's verdict is stated: the
//! Verify views, the console's measurements, a report. One spelling, so the
//! same value never reads two ways on two surfaces.
//!
//! A value is four significant digits with an SI prefix where its unit takes
//! one; a limit is the bound its author wrote, without padding zeros; a
//! difference from a value, a margin or a change, sits at that value's
//! resolution in its notation, prefixed only where the value is. A prefix
//! letter never stands alone where a unit would be: half of a unitless
//! number is `0.5`, never `500 m`, which reads as metres.

use rspice_vocabulary::quantity::{QuantityPresentationPolicy, StatedUnit, UiNumberLocale};

use crate::number_format::{
    fmt_si_significant, grouped_count, is_plane_angle, names_no_unit, unit_takes_prefix,
};
use crate::run::PointsRan;
use crate::specification::SpecificationComparison;

use super::sheet::Sheet;

/// Whether [`format_value`] prints `value` with an SI prefix: `1.160 mA` is,
/// `12.60 V` and `12.60` are not.
fn prefixed(value: f64, unit: &str) -> bool {
    unit_takes_prefix(unit) && !format_value(value, unit).ends_with(&format!(" {unit}"))
}

impl Sheet {
    /// The rows a run holds no verdict on for want of values: `1 not
    /// measured`, `1 not fully measured` where it was read at some of its
    /// points, or `1 not decided` where the run was cut short of it. `None`
    /// when every row was measured.
    #[must_use]
    pub fn unmeasured_words(&self) -> Option<String> {
        let part = self
            .rows
            .iter()
            .filter(|row| row.is_part_measured())
            .count();
        let none = self.summary.counts.not_measured.saturating_sub(part);
        let words = [
            (none, "not measured"),
            (part, "not fully measured"),
            (self.summary.counts.not_decided, "not decided"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, words)| format!("{} {words}", grouped_count(count)))
        .collect::<Vec<_>>();
        (!words.is_empty()).then(|| words.join(" \u{b7} "))
    }

    /// The run's points in words: `7 points`, or `252 of 1,201 points run`
    /// while some of them are not.
    #[must_use]
    pub fn points_words(&self) -> String {
        let (run, points) = (self.points_run(), self.points.len());
        if run < points {
            format!(
                "{} of {} points run",
                grouped_count(run),
                grouped_count(points)
            )
        } else {
            format!("{} points", grouped_count(points))
        }
    }
}

impl PointsRan {
    /// How far a run got that has not solved every point: `stopped after 3 of
    /// 1,203 points`, or `3 of 1,203 points so far` while it runs.
    #[must_use]
    pub fn words(self) -> String {
        let count = format!(
            "{} of {} points",
            grouped_count(self.ran),
            grouped_count(self.planned)
        );
        if self.ended {
            format!("stopped after {count}")
        } else {
            format!("{count} so far")
        }
    }
}

/// `number` followed by `unit`, or alone when there is no unit; a plane
/// angle stands against its number.
fn with_unit(number: &str, unit: &str) -> String {
    if unit.is_empty() {
        number.to_owned()
    } else if is_plane_angle(unit) {
        format!("{number}{unit}")
    } else {
        format!("{number} {unit}")
    }
}

/// The share of a value under which a difference from it is the rounding of
/// the numbers, not a distance.
const EQUAL_WITHIN: f64 = 1.0e-12;

/// How many significant digits a value is printed with.
pub(super) const VALUE_DIGITS: usize = 4;

/// The unit a number is printed with: none for a count or a ratio, whose
/// recorded unit is no unit (`3`, never `3 count`).
pub(super) fn printed(unit: &str) -> &str {
    if names_no_unit(unit) { "" } else { unit }
}

/// A measured value in engineering notation with its unit: four significant
/// digits, an SI prefix where the unit takes one.
#[must_use]
pub fn format_value(value: f64, unit: &str) -> String {
    fmt_si_significant(value, printed(unit), VALUE_DIGITS)
}

/// One bound of a limit in the notation of the values held against it,
/// without the zeros nobody wrote it with: `40 dB`, `1.2 mA`. A bound is an
/// authored number, so the formatter's rule that zeros are printed only where
/// a rounding resolved them leaves it as it was written.
#[must_use]
pub fn format_bound(value: f64, unit: &str) -> String {
    fmt_si_significant(value, printed(unit), VALUE_DIGITS)
}

/// The words a field that states `unit` opens with: the bound as it is
/// shown, when reading that back gives `value` again, otherwise every digit
/// of it, which always does.
#[must_use]
pub fn written_bound(
    value: f64,
    unit: StatedUnit<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> String {
    let shown = format_bound(value, unit.unit());
    let reads_back = |words: &str| {
        unit.read_understood(words, policy, locale)
            .is_ok_and(|read| read.to_bits() == value.to_bits())
    };
    if reads_back(&shown) {
        return shown;
    }
    let plain = format!("{value}");
    let digits = if plain.len() > 12 {
        format!("{value:e}")
    } else {
        plain
    };
    with_unit(&digits, unit.unit())
}

/// A limit as a verdict states it: `≥ 40 dB`, `≤ 1.2 mA`, `10 MHz … 20 MHz`,
/// `50 Ω ± 1 Ω`; `None` for a tracked specification, which bounds nothing.
#[must_use]
pub fn limit_text(comparison: &SpecificationComparison, unit: &str) -> Option<String> {
    let bound = |value: f64| format_bound(value, unit);
    match *comparison {
        SpecificationComparison::Tracked => None,
        SpecificationComparison::Minimum { limit } => Some(format!("\u{2265} {}", bound(limit))),
        SpecificationComparison::Maximum { limit } => Some(format!("\u{2264} {}", bound(limit))),
        SpecificationComparison::Range { minimum, maximum } => {
            Some(format!("{} \u{2026} {}", bound(minimum), bound(maximum)))
        }
        SpecificationComparison::EqualWithin { target, tolerance } => {
            Some(format!("{} \u{00b1} {}", bound(target), bound(tolerance)))
        }
    }
}

/// `value` times ten to the `decades`, by an exact power of ten.
fn shifted(value: f64, decades: i32) -> f64 {
    let factor = 10f64.powi(decades.unsigned_abs().min(300) as i32);
    if decades >= 0 {
        value * factor
    } else {
        value / factor
    }
}

/// The decade of the last digit [`format_value`] prints of `value`: four
/// significant digits end three decades under the leading one, whatever
/// prefix the unit takes. Zero prints to three decimals.
fn last_digit_decade(value: f64) -> i32 {
    if value == 0.0 || !value.is_finite() {
        return -3;
    }
    value.abs().log10().floor() as i32 - 3
}

/// A difference taken from `of` — a margin to a limit, a change from a
/// reference — in the notation of the values beside it and at their
/// resolution: rounded to the last digit `of` is printed with, no more
/// significant digits than a value, prefixed only where `of` is, and signed
/// either way. A margin of -0.6 dB from 39.40 dB reads `-0.60 dB`, a change
/// of -0.5 from 12.60 `-0.50`, and 40 µA from 1.160 mA `+40 µA`. A
/// difference too small for that resolution reads as a value of its own, so
/// a margin that fails its limit never reads as none: `-312.4 µV` from
/// 4.570 V.
#[must_use]
pub fn difference_text(difference: f64, of: f64, unit: &str) -> String {
    let unit = printed(unit);
    let decade = last_digit_decade(of);
    let steps = shifted(difference, -decade).round();
    if !steps.is_finite() {
        return format_value(difference, unit);
    }
    // What the rounding of a double leaves of two equal values is none.
    if steps == 0.0 && difference.abs() > of.abs() * EQUAL_WITHIN {
        let sign = if difference > 0.0 { "+" } else { "" };
        return format!("{sign}{}", format_value(difference, unit));
    }
    if steps == 0.0 {
        // No difference: zero spelled as the value is, on the side it falls.
        // A negative zero is a failure at the limit itself, and keeps its
        // sign.
        let sign = if difference > 0.0 {
            "+"
        } else if difference.is_sign_negative() {
            "\u{2212}"
        } else {
            ""
        };
        let shown = format_value(of, unit);
        let (number, rest) = shown
            .split_once(' ')
            .or_else(|| Some((shown.strip_suffix(unit)?, unit)))
            .unwrap_or((shown.as_str(), ""));
        let (mantissa, exponent) = number
            .find(['e', 'E'])
            .map_or((number, ""), |at| number.split_at(at));
        let decimals = mantissa
            .split_once('.')
            .map_or(0, |(_, digits)| digits.len());
        return with_unit(&format!("{sign}{:.decimals$}{exponent}", 0.0), rest);
    }
    let digits = (steps.abs().log10().floor() as usize + 1).min(VALUE_DIGITS);
    let rounded = shifted(steps, decade);
    let sign = if rounded > 0.0 { "+" } else { "" };
    let text = if prefixed(of, unit) {
        fmt_si_significant(rounded, unit, digits)
    } else {
        with_unit(&fmt_si_significant(rounded, "", digits), unit)
    };
    format!("{sign}{}", text.trim_end())
}
