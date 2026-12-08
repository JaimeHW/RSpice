//! Piecewise-linear points.
//!
//! A PWL source is defined by its breakpoints; time never goes back, so the
//! point list enforces ordering rather than leaving a descending source to
//! be rejected by the engine. Two points at one time are a vertical step.

use rspice_vocabulary::quantity::{EngineeringPrecision, parse_engineering_value};
use serde::{Deserialize, Serialize};
use std::fmt;

/// A single time-value point in a PWL waveform.
///
/// Represents one vertex of the piecewise linear function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PwlPoint {
    /// Time coordinate in seconds
    pub time: f64,
    /// Value (voltage or current) at this time
    pub value: f64,
}

impl PwlPoint {
    /// Create a new PWL point.
    pub fn new(time: f64, value: f64) -> Self {
        Self { time, value }
    }

    /// Create origin point (0, 0).
    pub fn origin() -> Self {
        Self::new(0.0, 0.0)
    }

    /// Validate that time is non-negative.
    pub fn validate(&self) -> Result<(), PwlValidationError> {
        if self.time < 0.0 {
            return Err(PwlValidationError::NegativeTime(self.time));
        }
        if !self.time.is_finite() {
            return Err(PwlValidationError::InvalidTime(self.time));
        }
        if !self.value.is_finite() {
            return Err(PwlValidationError::InvalidValue(self.value));
        }
        Ok(())
    }
}

impl Default for PwlPoint {
    fn default() -> Self {
        Self::origin()
    }
}

/// Errors that can occur during PWL data validation.
#[derive(Debug, Clone, PartialEq)]
pub enum PwlValidationError {
    /// Time value is negative.
    NegativeTime(f64),
    /// Time value is not finite (NaN or Inf).
    InvalidTime(f64),
    /// Value is not finite (NaN or Inf).
    InvalidValue(f64),
    /// A time comes before the one ahead of it.
    NonMonotonicTime { index: usize, prev: f64, curr: f64 },
    /// Parse error for time string.
    TimeParseError { index: usize, text: String },
    /// Parse error for value string.
    ValueParseError { index: usize, text: String },
    /// Empty data when at least one point is required.
    EmptyData,
}

impl fmt::Display for PwlValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NegativeTime(t) => write!(f, "Time cannot be negative: {}", t),
            Self::InvalidTime(t) => write!(f, "Invalid time value: {}", t),
            Self::InvalidValue(v) => write!(f, "Invalid value: {}", v),
            Self::NonMonotonicTime { index, prev, curr } => {
                write!(
                    f,
                    "Time must not go back: point {} has t={} after t={}",
                    index + 1,
                    curr,
                    prev
                )
            }
            Self::TimeParseError { index, text } => {
                write!(f, "Cannot parse time at point {}: '{}'", index + 1, text)
            }
            Self::ValueParseError { index, text } => {
                write!(f, "Cannot parse value at point {}: '{}'", index + 1, text)
            }
            Self::EmptyData => write!(f, "PWL data cannot be empty"),
        }
    }
}

impl std::error::Error for PwlValidationError {}

/// Collection of PWL points with parsing, validation, and serialization.
///
/// Maintains points in time-sorted order and validates monotonicity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PwlData {
    /// Time-value points (sorted by time).
    points: Vec<PwlPoint>,
    /// Whether to repeat the waveform.
    pub repeat: bool,
    /// Time delay before waveform starts.
    pub delay: f64,
}

impl PwlData {
    /// Create PWL data with initial points.
    #[cfg(test)]
    pub fn with_points(points: Vec<PwlPoint>) -> Self {
        let mut data = Self {
            points,
            repeat: false,
            delay: 0.0,
        };
        data.sort_by_time();
        data
    }

    /// Parse PWL data from space-separated string format.
    ///
    /// Format: "t1 v1 t2 v2 t3 v3 ..."
    ///
    /// Supports engineering notation (e.g., "0 0 1n 1 2n 0")
    pub fn parse(s: &str) -> Result<Self, PwlValidationError> {
        let s = s.trim();
        if s.is_empty() {
            return Err(PwlValidationError::EmptyData);
        }

        let tokens: Vec<&str> = s.split_whitespace().collect();

        if !tokens.len().is_multiple_of(2) {
            return Err(PwlValidationError::ValueParseError {
                index: tokens.len() / 2,
                text: "Odd number of values - expected time-value pairs".to_string(),
            });
        }

        let mut points = Vec::with_capacity(tokens.len() / 2);

        for (i, chunk) in tokens.chunks(2).enumerate() {
            let time = parse_engineering_value(chunk[0]).map_err(|_| {
                PwlValidationError::TimeParseError {
                    index: i,
                    text: chunk[0].to_string(),
                }
            })?;

            let value = parse_engineering_value(chunk[1]).map_err(|_| {
                PwlValidationError::ValueParseError {
                    index: i,
                    text: chunk[1].to_string(),
                }
            })?;

            points.push(PwlPoint::new(time, value));
        }

        // Authored PWL rows are ordered data. Do not sort malformed input into
        // validity: the editor must report a descending or duplicate time at
        // the row where it was authored.
        let data = Self::with_ordered_points(points);
        data.validate()?;
        Ok(data)
    }

    /// Serialize to space-separated string format.
    ///
    /// Uses a shortest round-trip decimal representation. Compact engineering
    /// formatting is useful for presentation, but scaling and rounding it can
    /// change an untouched `f64` when the text is parsed again.
    pub fn serialize(&self) -> String {
        self.points
            .iter()
            .map(|p| {
                format!(
                    "{} {}",
                    format_spice_number_lossless(p.time),
                    format_spice_number_lossless(p.value)
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Construct PWL data without changing the authored row order.
    pub(super) fn with_ordered_points(points: Vec<PwlPoint>) -> Self {
        Self {
            points,
            repeat: false,
            delay: 0.0,
        }
    }

    /// Validate the PWL data.
    ///
    /// Checks:
    /// - All times are non-negative and finite
    /// - All values are finite
    /// - Times never decrease; a repeated time is a step
    pub fn validate(&self) -> Result<(), PwlValidationError> {
        if self.points.is_empty() {
            return Err(PwlValidationError::EmptyData);
        }
        for point in &self.points {
            point.validate()?;
        }

        for i in 1..self.points.len() {
            let prev = self.points[i - 1].time;
            let curr = self.points[i].time;

            // A repeated time is a vertical step, which the engine plays.
            if curr < prev {
                return Err(PwlValidationError::NonMonotonicTime {
                    index: i,
                    prev,
                    curr,
                });
            }
        }

        Ok(())
    }

    /// Get the number of points.
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// Check if empty.
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Get points slice.
    pub fn points(&self) -> &[PwlPoint] {
        &self.points
    }

    /// Add a new point (will be sorted by time).
    pub fn add_point(&mut self, point: PwlPoint) {
        self.points.push(point);
        self.sort_by_time();
    }

    /// Remove a point at the given index.
    pub fn remove_point(&mut self, index: usize) -> Option<PwlPoint> {
        if index < self.points.len() {
            Some(self.points.remove(index))
        } else {
            None
        }
    }

    /// Sort points by time.
    pub fn sort_by_time(&mut self) {
        self.points.sort_by(|a, b| {
            a.time
                .partial_cmp(&b.time)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }

    /// Get time range (min, max).
    pub fn time_range(&self) -> Option<(f64, f64)> {
        if self.points.is_empty() {
            return None;
        }
        let min = self.points.first().map(|p| p.time).unwrap_or(0.0);
        let max = self.points.last().map(|p| p.time).unwrap_or(0.0);
        Some((min, max))
    }

    /// Get value range (min, max).
    pub fn value_range(&self) -> Option<(f64, f64)> {
        if self.points.is_empty() {
            return None;
        }
        let min = self
            .points
            .iter()
            .map(|p| p.value)
            .fold(f64::INFINITY, f64::min);
        let max = self
            .points
            .iter()
            .map(|p| p.value)
            .fold(f64::NEG_INFINITY, f64::max);
        Some((min, max))
    }
}

/// One summary value with its unit, as a reader writes it: the mantissa, a
/// space, then the prefix against the unit — `2 µs`, not `2u s`.
///
/// Six decimals at most, so a point typed to six digits reads back the way it
/// was typed. This text is read, never written: the deck takes the digits
/// [`format_spice_number_lossless`] produces, in the spelling a netlist
/// parses. Zero takes no prefix and no unit, which is how every other readout
/// in the product writes it.
pub(super) fn format_engineering_quantity(value: f64, unit: &str) -> String {
    let display = rspice_vocabulary::quantity::format_engineering_display_with(
        value,
        EngineeringPrecision::UpTo(6),
    );
    if value == 0.0 {
        return display;
    }
    let digits = display
        .trim_end_matches(|character: char| character.is_alphabetic() || character == '\u{b5}');
    let prefix = &display[digits.len()..];
    format!("{digits} {prefix}{unit}")
}

/// Format one finite SPICE number without losing any `f64` information.
///
/// Rust's float display uses the shortest decimal that round-trips to the
/// same binary value. Scientific notation is accepted by the SPICE quantity
/// parser, so no engineering-prefix rescaling is necessary here.
pub(super) fn format_spice_number_lossless(value: f64) -> String {
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialization_round_trips_high_precision_points_bit_exact() {
        let time = f64::from_bits(0x3ff0_0000_0000_0001);
        let value = f64::from_bits(0x3fd5_5555_5555_5555);
        let data = PwlData::with_points(vec![PwlPoint::origin(), PwlPoint::new(time, value)]);

        let reparsed = PwlData::parse(&data.serialize()).unwrap();

        assert_eq!(reparsed.points()[1].time.to_bits(), time.to_bits());
        assert_eq!(reparsed.points()[1].value.to_bits(), value.to_bits());
    }

    /// A PWL point typed to six digits should read back with that precision,
    /// with its prefix against its unit the way a reader writes it. The
    /// summary used to read `2u s`, in the deck's own spelling, with the unit
    /// floating a space away from the prefix that qualifies it.
    #[test]
    fn the_summary_line_shows_up_to_six_decimals_with_the_unit() {
        for (value, unit, expected) in [
            (3141.59, "s", "3.14159 ks"),
            (3.3e6, "V", "3.3 MV"),
            (2e-6, "s", "2 \u{b5}s"),
            (1e-18, "s", "1e-18 s"),
            (0.0, "V", "0"),
        ] {
            assert_eq!(
                format_engineering_quantity(value, unit),
                expected,
                "{value}"
            );
        }
    }

    /// Two points at one time are a vertical step, which the engine plays;
    /// a time that goes back is still refused, at the point that does it.
    #[test]
    fn a_repeated_time_is_a_step_and_a_backward_one_is_refused() {
        let step = PwlData::parse("0 0 1m 0 1m 1").expect("a step parses");
        assert_eq!(step.len(), 3);
        assert_eq!(
            PwlData::parse("0 0 2m 1 1m 0"),
            Err(PwlValidationError::NonMonotonicTime {
                index: 2,
                prev: 2e-3,
                curr: 1e-3
            })
        );
    }

    /// PWL rows are times and values, and both are authored with units far
    /// more often than without. `1ns` used to be a `TimeParseError` on a row
    /// a deck reads without complaint.
    #[test]
    fn a_row_authored_with_its_units_parses() {
        let data = PwlData::parse("0 0 1ns 5V 2ns 0").expect("units on a PWL row parse");

        let points = data.points();
        assert_eq!(points.len(), 3);
        assert_eq!(points[1].time, 1e-9);
        assert_eq!(points[1].value, 5.0);
        assert_eq!(points[2].time, 2e-9);
    }
}
