//! What a spectrum reads of known tones when its samples are fewer than the
//! record's rows, or the record is long, or late.

use std::f64::consts::TAU;

use super::*;
use crate::fft::data::{FftData, SpectrumAnalysis, SpectrumNormalization, SpectrumTransform};
use crate::fft::window::WindowFunction;

/// A record of `steps` steps of `step` seconds from `start`, each tone given
/// as its periods in the record and its amplitude. The last row ends the
/// record's one period.
fn tones(start: f64, step: f64, steps: usize, tones: &[(f64, f64)]) -> (Vec<f64>, Vec<f64>) {
    let time = (0..=steps)
        .map(|index| start + index as f64 * step)
        .collect();
    let values = (0..=steps)
        .map(|index| {
            let part = index as f64 / steps as f64;
            tones
                .iter()
                .map(|(periods, amplitude)| amplitude * (TAU * (periods * part).fract()).sin())
                .sum()
        })
        .collect();
    (time, values)
}

/// A sine of `periods` periods as an adaptive run writes it: `steps` steps
/// from half to one and a half times their mean.
fn adaptive_sine(steps: usize, periods: f64) -> (Vec<f64>, Vec<f64>) {
    let time = (0..=steps)
        .map(|index| {
            let wander = if index == 0 || index == steps {
                0.0
            } else {
                0.25 * (index as f64 * 0.7).sin()
            };
            (index as f64 + wander) / steps as f64
        })
        .collect::<Vec<_>>();
    let values = time
        .iter()
        .map(|time| (TAU * periods * time).sin())
        .collect();
    (time, values)
}

fn spectrum(
    (time, values): &(Vec<f64>, Vec<f64>),
    options: FftInputOptions,
    window: WindowFunction,
) -> (FftData, SpectrumAnalysis) {
    let input = prepare_fft_input_with_options("V(out)", time, values, options)
        .expect("the record gives samples");
    let data = FftData::from_record(
        "V(out)",
        &input.samples,
        input.sample_rate,
        &SpectrumTransform::new(window, SpectrumNormalization::Peak),
    )
    .expect("the samples give a spectrum");
    let analysis = SpectrumAnalysis::analyze(&data, 2).expect("its figures");
    (data, analysis)
}

fn count(samples: usize) -> FftInputOptions {
    FftInputOptions::default().with_target_samples(Some(samples))
}

/// A tone that stands in one bin alone: its level in dB of its own
/// amplitude, and everything else more than 150 dB under it.
fn assert_clean(analysis: &SpectrumAnalysis, what: &str) {
    let level = analysis.fundamental_db.expect("a level");
    assert!(level.abs() < 1.0e-6, "{what}: {level} dB");
    let (snr, sfdr) = (analysis.snr_db.unwrap(), analysis.sfdr_db.unwrap());
    assert!(snr > 150.0 && sfdr > 150.0, "{what}: {snr} dB, {sfdr} dB");
}

/// 1001 periods in 65,536 steps, read at 4096 samples and at counts that
/// share no factor with the record.
#[test]
fn a_coherent_tone_stays_clean_at_any_count() {
    let record = tones(0.0, 1.0e-9, 65_536, &[(1001.0, 1.0)]);
    for samples in [4096, 4095, 5000, 10_007, 65_535, 65_536] {
        let (data, analysis) = spectrum(&record, count(samples), WindowFunction::Rectangular);
        assert_eq!(data.fft_size, samples);
        assert_eq!(analysis.fundamental_bin, Some(1001));
        assert_clean(&analysis, &format!("{samples} samples"));
    }
    // The same samples asked for as a rate.
    let rate = FftInputOptions::default().with_target_rate(Some(4096.0 / 65_536.0e-9));
    let (data, analysis) = spectrum(&record, rate, WindowFunction::Rectangular);
    assert_eq!(data.fft_size, 4096);
    assert_clean(&analysis, "a rate");
}

/// What the axis shows is at its level, up to its last bins, and what lies
/// above half the rate is gone rather than folded onto the axis: bin 2200 of
/// the record would come back in bin 1896 of 4096.
#[test]
fn reducing_keeps_the_band_shown_and_folds_nothing_back() {
    let shown = [(100.0, 1.0), (1638.0, 0.5), (1843.0, 0.25), (2040.0, 0.125)];
    let folded = [(2200.0, 1.0), (9000.0, 1.0)];
    let record = tones(0.0, 1.0e-9, 65_536, &[&shown[..], &folded[..]].concat());
    let (data, _) = spectrum(&record, count(4096), WindowFunction::Rectangular);
    for (bin, point) in data.points.iter().enumerate() {
        let expected = shown
            .iter()
            .find(|(periods, _)| *periods == bin as f64)
            .map_or(0.0, |(_, amplitude)| *amplitude);
        assert!(
            (point.magnitude - expected).abs() < 1.0e-9,
            "bin {bin}: {} against {expected}",
            point.magnitude
        );
    }
}

/// A tone between two bins, whose record does not close on itself, reads its
/// amplitude under a flat top, and its skirt is the window's own: ten bins
/// away no bin of the reduced record is higher than the full record's
/// highest by more than their windows' lengths make them differ. The bins at
/// zero hold the record's mean, which is taken out of it.
#[test]
fn an_incoherent_tone_keeps_its_level_and_its_skirt() {
    let record = tones(0.0, 1.0e-9, 65_536, &[(300.37, 1.0)]);
    let highest_far_bin = |data: &FftData| {
        data.points
            .iter()
            .enumerate()
            .filter(|(bin, _)| bin.abs_diff(300) > 10 && (10..1900).contains(bin))
            .map(|(_, point)| 20.0 * point.magnitude.log10())
            .fold(f64::NEG_INFINITY, f64::max)
    };
    let auto = FftInputOptions::default();
    let (full, _) = spectrum(&record, auto, WindowFunction::BlackmanHarris);
    let (reduced, _) = spectrum(&record, count(4096), WindowFunction::BlackmanHarris);
    let (full, reduced) = (highest_far_bin(&full), highest_far_bin(&reduced));
    assert!(
        full < -90.0 && reduced < full + 0.5,
        "{full} dB, {reduced} dB"
    );
    for options in [auto, count(4096)] {
        let (_, analysis) = spectrum(&record, options, WindowFunction::FlatTop);
        let level = analysis.fundamental_db.expect("a level");
        assert!(level.abs() < 0.02, "{level} dB");
    }
}

/// 10,007 rows at steps of no pattern, read at 4096 samples. Between two
/// rows the record is a straight line, which misses a sine by at most
/// `(ωh)²/8`: 2.8e-4 of it at the longest steps here, 1.5 of the 200 to a
/// period.
#[test]
fn an_adaptive_record_is_read_at_any_count_and_on_auto() {
    let record = adaptive_sine(10_006, 50.0);
    for (options, samples) in [
        (count(4096), 4096),
        (count(8191), 8191),
        (count(16_384), 16_384),
        (FftInputOptions::default(), 10_125),
        (
            FftInputOptions::default().with_target_rate(Some(5000.0)),
            5000,
        ),
    ] {
        let (data, analysis) = spectrum(&record, options, WindowFunction::Rectangular);
        assert_eq!(data.fft_size, samples);
        assert_eq!(analysis.fundamental_bin, Some(50));
        let level = analysis.fundamental_db.expect("a level");
        let missed = 2.8e-4_f64;
        assert!(level.abs() < 20.0 * (1.0 + missed).log10(), "{level} dB");
        let sfdr = analysis.sfdr_db.unwrap();
        assert!(sfdr > -20.0 * missed.log10(), "{sfdr} dB");
    }
}

/// A record of a length no plan is made for, and one longer than any
/// transform, on Auto and at a count.
#[test]
fn a_long_record_gets_a_spectrum_whatever_its_length() {
    let prime = tones(0.0, 1.0e-9, 300_007, &[(1001.0, 1.0)]);
    let (data, analysis) = spectrum(
        &prime,
        FftInputOptions::default(),
        WindowFunction::Rectangular,
    );
    assert_eq!(data.fft_size, 300_007);
    assert_clean(&analysis, "300,007 rows");

    let long = tones(0.0, 1.0e-9, 1_500_000, &[(1001.0, 1.0)]);
    for (options, samples) in [
        (FftInputOptions::default(), MAX_REFERENCE_RESAMPLE_POINTS),
        (count(65_536), 65_536),
    ] {
        let (data, analysis) = spectrum(&long, options, WindowFunction::Rectangular);
        assert_eq!(data.fft_size, samples);
        assert_clean(&analysis, &format!("1,500,000 rows at {samples}"));
    }
}

/// 100 µs at steps of 1 ns, read from 10 ms into a run on, where the times
/// are written to 1.7e-18 s.
#[test]
fn a_short_record_late_in_a_run_gets_a_spectrum() {
    let record = tones(9.99e-3, 1.0e-9, 110_000, &[(1100.0, 1.0)]);
    let late =
        FftInputOptions::default().with_time_window(Some(FftTimeWindow::new(10.0e-3, 10.1e-3)));
    for options in [late, late.with_target_samples(Some(16_384))] {
        let (data, analysis) = spectrum(&record, options, WindowFunction::Rectangular);
        assert!((data.frequency_resolution() - 1.0e4).abs() < 1.0e-6);
        assert_eq!(analysis.fundamental_bin, Some(1000));
        assert_clean(&analysis, "a late record");
    }
}

/// Auto takes a uniform record's own samples, a resampled one's rounded up
/// to a length that transforms fast, and shares them equally among averages
/// that each still fit the longest transform, padding included.
#[test]
fn auto_takes_as_many_samples_as_the_record_and_the_transform_allow() {
    for (rows, uniform, averages, padding, expected) in [
        (10_006, true, 1, 1, 10_006),
        (10_006, false, 1, 1, 10_125),
        (10_006, true, 8, 1, 10_000),
        (300_007, true, 1, 1, 300_007),
        (300_007, false, 1, 1, 303_750),
        (300_007, true, 1, 8, 131_072),
        (300_007, false, 1, 8, 131_072),
        (1_500_000, true, 1, 1, 1_048_576),
        (1_500_000, false, 7, 1, 1_032_192),
        (500, false, 64, 1, 500),
    ] {
        assert_eq!(
            auto_sample_count(rows, uniform, averages, padding),
            expected,
            "{rows} rows, uniform {uniform}, {averages} averages, padding {padding}"
        );
    }
}
