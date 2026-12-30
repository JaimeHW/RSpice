//! How many periods of the fundamental a record holds, and which of its
//! figures that limits.
//!
//! A tone that fits its record a whole number of times stands in the bins its
//! window's main lobe spans. One that does not leaves a skirt past them, over
//! hundreds of bins through a Hanning window, and a measurement reads that
//! skirt as noise and spurs. The skirt follows from the window and from how
//! far the tone lies off its bin, so what it adds to a figure is known.

use std::f64::consts::TAU;

use super::FftData;
use crate::fft::window::{WindowFunction, try_generate_window};

/// The most samples the window's shape is taken at: the shape is smooth, and
/// a longer record differs from it only at its ends, which are allowed for.
const SHAPE_SAMPLES: usize = 512;
/// The bins either side of the tone its skirt is summed over. A skirt falls
/// at least as the square of its distance, so what lies past them is under a
/// fiftieth of it.
const SKIRT_BINS: usize = 64;
/// A count of periods is whole when it reads so to two decimals.
const WHOLE_WITHIN: f64 = 0.005;
/// The share of a noise figure's power the skirt has to make up before the
/// figure is said to measure the window: a tenth is about half a decibel.
const NOISE_SHARE: f64 = 0.1;
/// The share of the largest spur's power the skirt has to make up at the
/// spur's bin before that spur is the skirt itself.
const SPUR_SHARE: f64 = 0.5;

/// How a record fits the fundamental its figures are read against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecordFit {
    /// The periods of the fundamental one transformed record holds.
    pub periods: f64,
    /// The fundamental's frequency in hertz, read off its bin and the next
    /// through the window's own shape.
    pub frequency: f64,
    /// The equal records whose powers were averaged.
    records: usize,
    /// SNR and the noise floor read the fundamental's skirt.
    pub limits_noise: bool,
    /// SINAD, and ENOB with it, reads the fundamental's skirt.
    pub limits_sinad: bool,
    /// The largest spur is the fundamental's skirt.
    pub limits_sfdr: bool,
}

/// The powers a measurement read, each over the fundamental's own power.
#[derive(Debug, Clone, Copy)]
pub(super) struct Readings {
    pub noise: Option<f64>,
    pub noise_and_distortion: Option<f64>,
    /// The largest spur's bin and its power.
    pub spur: Option<(usize, f64)>,
}

impl RecordFit {
    /// The fit of `fft`'s record to the tone at `bin`, the bins either side
    /// of which `guard_bins` of the record were claimed for it. None for a
    /// record too short to tell.
    pub(super) fn of(
        fft: &FftData,
        bin: usize,
        guard_bins: usize,
        readings: Readings,
    ) -> Option<Self> {
        let padding = fft.padding().max(1);
        let record = fft.fft_size / padding;
        let shape = WindowShape::new(fft.window, record)?;
        let off = shape.offset(fft, bin, padding)?;
        let periods = bin as f64 / padding as f64 + off;
        let mut fit = Self {
            periods,
            frequency: periods * padding as f64 * fft.frequency_resolution(),
            records: fft.averages().max(1),
            limits_noise: false,
            limits_sinad: false,
            limits_sfdr: false,
        };
        if fit.is_whole() || !fit.frequency.is_finite() {
            return Some(fit);
        }
        // The fundamental's own power as the measurement reads it: the one
        // bin through the rectangular window, else every bin claimed for it.
        let level_at = |bins: f64| shape.at(bins - off).powi(2);
        let (carrier, one_bin) = if fft.window == WindowFunction::Rectangular {
            (level_at(0.0), level_at(0.0))
        } else {
            let claimed = (1..=guard_bins).fold(level_at(0.0), |sum, bins| {
                sum + level_at(bins as f64) + level_at(-(bins as f64))
            });
            (claimed, shape.at(0.0).powi(2))
        };
        let skirt: f64 = (guard_bins + 1..=guard_bins + SKIRT_BINS)
            .map(|bins| level_at(bins as f64) + level_at(-(bins as f64)))
            .sum();
        let reads_skirt =
            |power: Option<f64>| power.is_some_and(|power| skirt / carrier >= NOISE_SHARE * power);
        fit.limits_noise = reads_skirt(readings.noise);
        fit.limits_sinad = reads_skirt(readings.noise_and_distortion);
        fit.limits_sfdr = readings.spur.is_some_and(|(spur, power)| {
            let bins = (spur as f64 - bin as f64) / padding as f64;
            bins.abs() <= (guard_bins + SKIRT_BINS) as f64
                && level_at(bins) / one_bin >= SPUR_SHARE * power
        });
        Some(fit)
    }

    /// Whether the record holds a whole number of periods.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        (self.periods - self.periods.round()).abs() < WHOLE_WITHIN
    }

    /// The part of the record `[start, end)` that holds whole periods, and
    /// how many: the record's end is kept and its start moved, since what a
    /// run settles from lies at its start. None where the record holds whole
    /// periods as it is, or not one.
    #[must_use]
    pub fn whole_periods(&self, end: f64) -> Option<(f64, f64, f64)> {
        let whole = self.periods.floor() * self.records as f64;
        if self.is_whole() || whole < 1.0 {
            return None;
        }
        let start = end - whole / self.frequency;
        (start.is_finite() && start < end).then_some((start, end, whole))
    }

    /// The periods the averaged records hold together.
    #[must_use]
    pub fn total_periods(&self) -> f64 {
        self.periods * self.records as f64
    }
}

/// A window's transform near a tone, for a record of a given length.
struct WindowShape {
    /// Each sample's phase one bin off the tone, and its weight.
    samples: Vec<(f64, f64)>,
}

impl WindowShape {
    fn new(window: WindowFunction, record: usize) -> Option<Self> {
        let count = record.min(SHAPE_SAMPLES);
        if count < 4 {
            return None;
        }
        let shape = try_generate_window(window, count).ok()?;
        let steps = (count - 1) as f64;
        let record_steps = (record - 1) as f64;
        // A window of `record` samples ends on its last sample, one step
        // short of the record's own end.
        let turn = TAU * record_steps / record as f64;
        Some(Self {
            samples: shape
                .into_iter()
                .enumerate()
                .map(|(index, value)| {
                    let weight = if index == 0 || index + 1 == count {
                        0.5 / steps + 0.5 / record_steps
                    } else {
                        1.0 / steps
                    };
                    (turn * (index as f64 / steps - 0.5), value * weight)
                })
                .collect(),
        })
    }

    /// The transform `bins` of the record off the tone.
    fn at(&self, bins: f64) -> f64 {
        self.samples
            .iter()
            .map(|(phase, weight)| weight * (phase * bins).cos())
            .sum()
    }

    /// How far the tone at `bin` lies off it, in bins of the record: where
    /// the window's shape puts the ratio between that bin and the larger of
    /// the two beside it.
    fn offset(&self, fft: &FftData, bin: usize, padding: usize) -> Option<f64> {
        let level = |bin: usize| fft.points.get(bin).map_or(0.0, |point| point.magnitude);
        let below = bin.checked_sub(padding).map_or(0.0, level);
        let above = level(bin + padding);
        let ratio = below.max(above) / level(bin);
        if !ratio.is_finite() {
            return None;
        }
        let (mut near, mut far) = (0.0, 0.5);
        for _ in 0..32 {
            let middle = 0.5 * (near + far);
            if self.at(1.0 - middle) < ratio * self.at(middle) {
                near = middle;
            } else {
                far = middle;
            }
        }
        let off = 0.5 * (near + far);
        Some(if above >= below { off } else { -off })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SpectrumAnalysis, SpectrumMeasurement, SpectrumNormalization};
    use super::*;

    const RATE: f64 = 40.0e6;
    const TONE: f64 = 1.0e6;

    /// The figures of a clean 1 MHz sine through `window`, over `periods`,
    /// beside a second tone `spur` times its height.
    fn measured(window: WindowFunction, periods: f64, spur: f64) -> SpectrumAnalysis {
        let samples: Vec<f64> = (0..(periods * RATE / TONE).round() as usize)
            .map(|index| {
                let turn = TAU * index as f64 / RATE;
                (turn * TONE).sin() + spur * (turn * 7.3 * TONE).sin()
            })
            .collect();
        let fft = FftData::from_time_domain_with_normalization(
            "V(out)",
            &samples,
            RATE,
            window,
            SpectrumNormalization::Rms,
        )
        .expect("a spectrum");
        SpectrumAnalysis::measure(&fft, &SpectrumMeasurement::default()).expect("figures")
    }

    /// A record that ends part way through a period spreads its tone over the
    /// noise, and the figures that read that spread say so; one of whole
    /// periods marks none, and neither does a figure the circuit's own spur
    /// or a window of low sidelobes decides.
    #[test]
    fn a_record_of_part_periods_marks_the_figures_its_window_limits() {
        let limits = |fit: RecordFit| (fit.limits_noise, fit.limits_sinad, fit.limits_sfdr);

        let part = measured(WindowFunction::Hanning, 250.3, 0.0);
        let fit = part.record_fit.expect("a fit");
        assert!((fit.periods - 250.3).abs() < 1.0e-3, "{fit:?}");
        assert!((fit.frequency / TONE - 1.0).abs() < 1.0e-5, "{fit:?}");
        assert_eq!(limits(fit), (true, true, true), "{part:?}");

        // The part offered ends where the record ends, holds 250 of them,
        // and is whole when it is measured in its turn.
        let end = 250.3 / TONE;
        let (start, stop, whole) = fit.whole_periods(end).expect("an offer");
        assert_eq!((stop, whole), (end, 250.0));
        assert!((start * TONE - 0.3).abs() < 2.0e-3, "{start}");

        let exact = measured(WindowFunction::Hanning, 250.0, 0.0);
        let fit = exact.record_fit.expect("a fit");
        assert_eq!(fit.periods.round(), 250.0);
        assert!(fit.is_whole(), "{fit:?}");
        assert_eq!(limits(fit), (false, false, false));
        assert_eq!(fit.whole_periods(250.0 / TONE), None);
        assert!(exact.snr_db > part.snr_db.map(|snr| snr + 20.0));

        // A spur 40 dB down is the circuit's, whatever the skirt adds to the
        // noise beside it.
        let spurred = measured(WindowFunction::BlackmanHarris, 250.3, 0.01);
        let fit = spurred.record_fit.expect("a fit");
        assert!(!fit.is_whole());
        assert_eq!(limits(fit), (false, false, false), "{spurred:?}");
    }
}
