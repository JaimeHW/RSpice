//! Xyce's `FOUR` measure: the Fourier series of a window's last period.
//!
//! Xyce does not integrate the accepted steps. It fits a natural cubic
//! spline through the steps of the last period, samples it on an even grid
//! and takes a discrete Fourier series of the grid (N_IO_MeasureFourier.C:
//! getLastPeriod_ 159-195, interpolateData_ 244-308, calculateFT_ 317-354).
//! The measure's value is the total harmonic distortion of that series.

use crate::Value;
use crate::analysis::fourier::resolved_fundamental;

/// First instant of the final complete cycle. A rounding allowance on
/// the period scales with the clock. An absolute tolerance in seconds
/// can accept a fraction of a cycle at high frequency.
pub(super) fn last_period_start(at: Value, end: Value) -> Option<Value> {
    let period = at.recip();
    if !(period > 0.0 && period.is_finite() && end.is_finite()) {
        return None;
    }
    let start = end - period;
    if start.abs() <= 4.0 * Value::EPSILON * period {
        Some(0.0)
    } else {
        (start > 0.0 && start < end).then_some(start)
    }
}

/// The total harmonic distortion, in percent, of the last period `1/at` of
/// `time`/`values` (the window's accepted steps), as Xyce's `FOUR` measure
/// reports it: harmonics 2 to `num_freq - 1` over the fundamental. An error
/// when `at` is not positive, or the window holds less than one period or
/// too few steps for a spline, where Xyce leaves the measure at its default
/// value.
pub(super) fn xyce_total_harmonic_distortion(
    time: &[Value],
    values: &[Value],
    at: Value,
    num_freq: usize,
    grid_size: usize,
) -> Result<Value, &'static str> {
    const SHORT_WINDOW: &str = "the window holds less than one period of AT";
    if time.len() != values.len() {
        return Err("the Fourier spline requires one value at every time");
    }
    let end_time = *time.last().ok_or(SHORT_WINDOW)?;
    let period = at.recip();
    let last_period_start = last_period_start(at, end_time).ok_or(SHORT_WINDOW)?;
    let start = if last_period_start == 0.0 {
        0
    } else {
        time.partition_point(|&time| time <= last_period_start)
            .checked_sub(1)
            .ok_or(SHORT_WINDOW)?
    };
    let time = &time[start..];
    let values = &values[start..];
    if num_freq < 2 || grid_size == 0 {
        return Err("the Fourier grid cannot resolve a fundamental");
    }

    // Repeated observations at a breakpoint can describe the same knot.
    // Keep one copy so the spline never divides by a zero interval. Two
    // distinct limits at the same time cannot define a single cubic spline.
    let (mut times, mut samples);
    let (time, values) = if let Some(i) = time.windows(2).position(|pair| pair[1] <= pair[0]) {
        times = time[..=i].to_vec();
        samples = values[..=i].to_vec();
        for j in i + 1..time.len() {
            if time[j] < time[j - 1] || (time[j] == time[j - 1] && values[j] != values[j - 1]) {
                return Err("the Fourier spline requires a single value at each increasing time");
            }
            if time[j] > time[j - 1] {
                times.push(time[j]);
                samples.push(values[j]);
            }
        }
        (times.as_slice(), samples.as_slice())
    } else {
        (time, values)
    };

    // interpolateData_ and calculateFT_.
    let step = period / grid_size as Value;
    let offset = crate::analysis::fourier::common_level(values);
    let grid = crate::analysis::fourier::natural_spline_grid(
        time,
        values,
        offset,
        last_period_start,
        step,
        grid_size,
    )
    .ok_or(SHORT_WINDOW)?;
    // Only the centered samples enter the carrier sum. Keep room for
    // the DC aliases without treating the removed level as roundoff.
    let scale = grid
        .iter()
        .fold(0.0_f64, |peak, value| peak.max(value.abs()));
    let gain = crate::analysis::fourier::binary_unit(scale.max(offset.abs())).recip();
    let scale = scale * gain;
    let mut bins = Vec::new();
    bins.try_reserve_exact(num_freq)
        .map_err(|_| "the Fourier spectrum is too large")?;
    bins.resize(num_freq, (0.0, 0.0));
    for (i, value) in grid.into_iter().enumerate() {
        let value = value * gain;
        for (harmonic, (sine, cosine)) in bins.iter_mut().enumerate() {
            let angle =
                harmonic as Value * 2.0 * std::f64::consts::PI * i as Value / grid_size as Value;
            let (s, c) = angle.sin_cos();
            *sine += value * s;
            *cosine += value * c;
        }
    }
    // Restore the offset only in DC and its sampling aliases. The full
    // level still sets the minimum carrier the measurement can resolve.
    if offset != 0.0 {
        for (_, cosine) in bins.iter_mut().step_by(grid_size) {
            *cosine += (offset * gain) * grid_size as Value;
        }
    }
    let magnitude = |harmonic: usize| {
        let sine = bins[harmonic].0 * 2.0 / grid_size as Value;
        let cosine = bins[harmonic].1 * 2.0 / grid_size as Value;
        sine.hypot(cosine)
    };
    let fundamental = magnitude(1);
    if !resolved_fundamental(fundamental, scale, grid_size) {
        return Err("the Fourier fundamental is zero or below numerical resolution");
    }
    let distortion = (2..num_freq)
        .map(|harmonic| (magnitude(harmonic) / fundamental).powi(2))
        .sum::<Value>();
    Ok(100.0 * distortion.sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_breakpoint_values_use_one_spline_knot() {
        let thd = |time: &[Value], values: &[Value]| {
            xyce_total_harmonic_distortion(time, values, 1.0, 10, 200)
        };
        let times = [0.0, 0.25, 0.5, 0.75, 1.0];
        let values = [0.0, 1.0, 0.0, -1.0, 0.0];
        let expected = thd(&times, &values).unwrap();
        let times = [0.0, 0.25, 0.5, 0.5, 0.75, 1.0];
        assert_eq!(thd(&times, &[0.0, 1.0, 0.0, 0.0, -1.0, 0.0]), Ok(expected));
        assert!(thd(&times, &[0.0, 1.0, 0.0, 2.0, -1.0, 0.0]).is_err());
    }

    #[test]
    fn spline_and_harmonic_ratio_survive_changes_in_time_and_level_units() {
        for period in [1e-160, 1.0, 1e160] {
            let time: Vec<_> = (0..=256).map(|i| period * (i as Value / 256.)).collect();
            for level in [1e-305, 1.0, 1e307] {
                let values: Vec<_> = (0..=256)
                    .map(|i| {
                        let angle = std::f64::consts::TAU * i as Value / 256.;
                        level * (angle.sin() + 0.1 * (3. * angle).sin())
                    })
                    .collect();
                let thd =
                    xyce_total_harmonic_distortion(&time, &values, 1. / period, 10, 200).unwrap();
                assert!(
                    (thd - 10.).abs() < 1e-4,
                    "period={period:e} level={level:e} THD={thd}"
                );
            }
        }
    }

    #[test]
    fn a_resolved_carrier_keeps_its_distortion_on_a_dc_bias() {
        let time: Vec<_> = (0..=12).map(|i| i as Value / 12.).collect();
        let thd = |offset| {
            let samples: Vec<_> = (0..=12).map(|i| offset + i.min(12 - i) as Value).collect();
            xyce_total_harmonic_distortion(&time, &samples, 1., 10, 200).unwrap()
        };
        for level in [
            2_f64.powi(40),
            -2_f64.powi(44),
            2_f64.powi(51),
            -2_f64.powi(51),
        ] {
            assert!((thd(level) - thd(0.)).abs() < 1e-12);
        }
    }

    #[test]
    fn a_dc_offset_cannot_be_used_as_a_carrier() {
        let time: Vec<_> = (0..=200).map(|i| i as Value / 200.0).collect();
        for level in [0.0, 1.0, -5.0, 1e-180] {
            let values = vec![level; time.len()];
            assert!(
                xyce_total_harmonic_distortion(&time, &values, 1.0, 10, 200)
                    .unwrap_err()
                    .contains("fundamental")
            );
            let spectrum = crate::analysis::fourier::FourierAnalysis::new(
                crate::analysis::fourier::FourierConfig::new(1.0),
            )
            .analyze(&time, &values)
            .unwrap();
            assert!(spectrum.thd.is_none());
        }
    }

    /// A fundamental with a tenth-amplitude third harmonic has 10 % THD, and
    /// the series reads only the last period: the half-amplitude fifth
    /// harmonic of the first millisecond does not move it.
    #[test]
    fn the_last_period_gives_the_harmonic_ratio() {
        let at = 1.0e3;
        let steps = 2500;
        let time = (0..=steps)
            .map(|i| 2.5e-3 * i as Value / steps as Value)
            .collect::<Vec<_>>();
        let omega = 2.0 * std::f64::consts::PI * at;
        let values = time
            .iter()
            .map(|t| {
                let harmonic = if *t < 1.0e-3 {
                    0.5 * (5.0 * omega * t).sin()
                } else {
                    0.1 * (3.0 * omega * t).sin()
                };
                (omega * t).sin() + harmonic
            })
            .collect::<Vec<_>>();
        let thd = xyce_total_harmonic_distortion(&time, &values, at, 10, 200)
            .expect("two periods hold a last period");
        assert!((thd - 10.0).abs() < 1.0e-4, "{thd}");
        assert_eq!(
            xyce_total_harmonic_distortion(&time[..900], &values[..900], at, 10, 200),
            Err("the window holds less than one period of AT"),
            "less than one period"
        );
    }
}
