//! Delay extraction: the part of an entry's phase that only turns with
//! frequency, taken out before the fit so the poles follow what is left.
//!
//! A line several wavelengths long turns its transmission phase many times
//! across the band. A rational model follows each turn with a pole pair, so
//! its order grows with delay times bandwidth. Taking `e^{-sτ}` out first
//! leaves a response a few poles follow, and the delay is applied through
//! delay-line history when the model runs in time.
//!
//! The delay taken is a low percentile of the entry's group delay across the
//! band where the entry is not negligible, so what is left stays causal: a
//! resonance or a filter edge raises the group delay locally, but the floor
//! under it is the line's. It is taken only when that floor is steady, at
//! least four fifths of the median: a reflection spread along a lossy line
//! arrives from the first instant to the round trip, and its group delay has
//! no floor to take. A delay whose phase turns less than half a turn across
//! the band is left to the poles.

use num_complex::Complex64;

/// The share of the band's group-delay readings that lie below the delay
/// taken out.
const FLOOR_PERCENTILE: f64 = 0.1;

/// The least ratio of that floor to the median for the floor to be steady.
const STEADY_FLOOR: f64 = 0.8;

/// The delay, in the units of `1/omega`, to take out of one entry sampled at
/// `omega` (ascending, normalised) with values `values`; zero when none is.
/// Readings where the entry is below `floor` are not used.
pub(super) fn estimate(omega: &[f64], values: &[Complex64], floor: f64) -> f64 {
    let top = omega.iter().copied().fold(0.0, f64::max);
    match self::floor(omega, values, floor) {
        Some(Floor { delay, median })
            if delay > 0.0
                && delay * top >= std::f64::consts::PI
                && delay >= STEADY_FLOOR * median =>
        {
            delay
        }
        _ => 0.0,
    }
}

/// The floor of an entry's group delay across the band.
pub(super) struct Floor {
    pub delay: f64,
    pub median: f64,
}

/// The floor of the group delay of an entry sampled at `omega` with values
/// `values`, from the readings where it is not below `floor`; `None` without
/// two of them.
pub(super) fn floor(omega: &[f64], values: &[Complex64], floor: f64) -> Option<Floor> {
    let largest = values.iter().map(|v| v.norm()).fold(0.0, f64::max);
    let threshold = floor.max(1e-3 * largest);
    let mut readings = Vec::new();
    let mut previous: Option<(f64, f64)> = None;
    for (&w, &value) in omega.iter().zip(values) {
        if w <= 0.0 || value.norm() < threshold {
            previous = None;
            continue;
        }
        let phase = value.arg();
        if let Some((w0, phase0)) = previous {
            let mut step = phase - phase0;
            step -= (step / std::f64::consts::TAU).round() * std::f64::consts::TAU;
            if w > w0 {
                readings.push(-step / (w - w0));
            }
        }
        previous = Some((w, phase));
    }
    if readings.len() < 2 {
        return None;
    }
    readings.sort_by(f64::total_cmp);
    let percentile = |share: f64| readings[((readings.len() - 1) as f64 * share).round() as usize];
    Some(Floor {
        delay: percentile(FLOOR_PERCENTILE),
        median: percentile(0.5),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pure_delay_is_found_and_a_short_one_is_left() {
        let omega: Vec<f64> = (1..=400).map(|i| i as f64 / 400.0).collect();
        let line = |tau: f64| -> Vec<Complex64> {
            omega
                .iter()
                .map(|&w| Complex64::from_polar(0.9, -w * tau))
                .collect()
        };
        let long = estimate(&omega, &line(40.0), 1e-4);
        assert!((long - 40.0).abs() < 1e-9, "{long}");
        assert_eq!(estimate(&omega, &line(1.0), 1e-4), 0.0);
    }
}
