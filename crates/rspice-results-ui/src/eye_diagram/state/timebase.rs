//! Which result the reader set a bit period for, and how one is typed.

use rspice_results::number_format::typed::FieldUnit;
use serde::{Deserialize, Serialize};

use rspice_vocabulary::product::{AnalysisInstanceId, DatasetId};

/// Which result a timebase choice belongs to.
///
/// Keyed on the prepared analysis instance so the choice survives a re-run of
/// the same plan card — re-running is exactly when a reader wants to keep the
/// rate they set. Results that predate prepared-task provenance fall back to
/// the dataset plus the run-local analysis id, which is still exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EyeTimebaseKey {
    Prepared(AnalysisInstanceId),
    Legacy(DatasetId, u64),
}

impl EyeTimebaseKey {
    /// Only prepared keys are worth persisting: a legacy key names a
    /// run-local id that a later session will not mint again.
    pub fn is_persistable(&self) -> bool {
        matches!(self, Self::Prepared(_))
    }
}

const NOT_A_TIMEBASE: &str =
    "Type a data rate, such as 2.5 Gb/s, or a unit interval, such as 400 ps.";
const NOT_ABOVE_ZERO: &str = "The unit interval has to be above 0 s.";

/// Read a data rate or a unit interval from what the reader typed.
///
/// Both spellings are in daily use — a SerDes is quoted in gigabits per
/// second, a DDR strobe in picoseconds — so both are accepted and
/// disambiguated the way an engineer would: an explicit `b/s`, `bps`, `baud`
/// or `Hz`, the frequency of the clock that sends the bits, is a rate, and so
/// is any bare magnitude above a kilo, because nobody folds an eye at a
/// thousand seconds.
pub fn parse_eye_timebase(input: &str) -> Result<f64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(NOT_A_TIMEBASE.to_owned());
    }

    let lowered = trimmed.to_ascii_lowercase();
    let mut is_rate = false;
    let mut magnitude = trimmed;
    for suffix in ["bits/s", "bit/s", "baud", "bps", "b/s", "hz"] {
        if let Some(stripped) = lowered.strip_suffix(suffix) {
            is_rate = true;
            magnitude = &trimmed[..stripped.len()];
            break;
        }
    }

    let magnitude = magnitude.trim();
    // Nobody states a rate in millibits, so an m before the unit is mega.
    let magnitude = match magnitude.strip_suffix('m') {
        Some(number) if is_rate => std::borrow::Cow::Owned(format!("{number}M")),
        _ => std::borrow::Cow::Borrowed(magnitude),
    };
    let unit = FieldUnit::new(if is_rate { "" } else { "s" });
    let value = unit
        .read(&magnitude)
        .map_err(|_| NOT_A_TIMEBASE.to_owned())?;
    if value <= 0.0 {
        return Err(NOT_ABOVE_ZERO.to_owned());
    }

    let unit_interval = if is_rate || value > 1e3 {
        1.0 / value
    } else {
        value
    };
    if !(unit_interval.is_finite() && unit_interval > 0.0) {
        return Err(NOT_ABOVE_ZERO.to_owned());
    }
    Ok(unit_interval)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_and_periods_are_told_apart_by_unit_and_by_magnitude() {
        // Explicit rate units.
        assert!((parse_eye_timebase("1Gb/s").unwrap() - 1e-9).abs() < 1e-18);
        assert!((parse_eye_timebase("2.5 Gbps").unwrap() - 400e-12).abs() < 1e-18);
        assert!((parse_eye_timebase("10Gbaud").unwrap() - 100e-12).abs() < 1e-18);
        for rate in [
            "100 Mb/s",
            "100Mbps",
            "100 Mbaud",
            "100Megb/s",
            "100M",
            "100mb/s",
            "100 MHz",
            "100MHZ",
            "100000 kHz",
        ] {
            assert_eq!(parse_eye_timebase(rate), Ok(1.0 / 100e6), "{rate}");
        }
        // A bare magnitude above a kilo is a rate; nobody folds at 1e9 s.
        assert!((parse_eye_timebase("1G").unwrap() - 1e-9).abs() < 1e-18);
        // Times stay times.
        assert!((parse_eye_timebase("400p").unwrap() - 400e-12).abs() < 1e-18);
        assert!((parse_eye_timebase("1ns").unwrap() - 1e-9).abs() < 1e-18);
        assert!((parse_eye_timebase("1n").unwrap() - 1e-9).abs() < 1e-18);
    }

    #[test]
    fn a_timebase_that_is_not_a_positive_time_is_refused() {
        assert!(parse_eye_timebase("").is_err());
        assert!(parse_eye_timebase("0").is_err());
        assert!(parse_eye_timebase("-1n").is_err());
        assert!(parse_eye_timebase("fast").is_err());
    }
}
