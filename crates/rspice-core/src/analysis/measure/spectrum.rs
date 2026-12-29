//! Xyce's `.MEASURE FFT` statistics: the ENOB, SFDR, SNR, SNDR and THD of
//! the spectrum of the last `.FFT` of the measured output
//! (N_IO_MeasureFFT.C, N_IO_FFTAnalysis.C:801-990).

use super::MeasureResult;
use crate::Value;
use crate::analysis::transient::{TransientFftBin, TransientFftResult};
use crate::netlist::FftWindow;
use crate::netlist::measure::{FftMetric, MeasureStatement, MeasureType};

/// Xyce's `.FFT` noise floor (N_IO_FFTAnalysis.C:95): SNR reports its
/// reciprocal when no bin counts as noise, and THD in dB never drops below
/// it.
const NOISE_FLOOR: Value = 1.0e-10;

/// One entry per selected result, so different windows, transforms and
/// runs never share a reduction even if the signal names match.
pub(super) struct Spectra<'a> {
    spectra: &'a [TransientFftResult],
    reduced: std::collections::HashMap<usize, Result<Bins<'a>, String>>,
}

impl<'a> Spectra<'a> {
    pub(super) fn new(spectra: &'a [TransientFftResult]) -> Self {
        Self {
            spectra,
            reduced: Default::default(),
        }
    }

    pub(super) fn evaluate(&mut self, statement: &MeasureStatement) -> MeasureResult {
        let name = &statement.name;
        let MeasureType::FftMetric {
            metric,
            signal,
            bin_size,
            min_freq,
            max_freq,
            harmonics,
        } = &statement.measure_type
        else {
            return MeasureResult::failed(
                name,
                "a .MEASURE FFT reads ENOB, SFDR, SNR, SNDR or THD, or a PARAM or EQN of them",
            );
        };
        // fixupFFTMeasures binds the last `.FFT` whose output is the measure's.
        let Some((index, spectrum)) = self
            .spectra
            .iter()
            .enumerate()
            .rev()
            .find(|(_, spectrum)| same_output(&spectrum.output_name, signal))
        else {
            return MeasureResult::failed(
                name,
                &format!("no .FFT statement has the output {signal}"),
            );
        };
        let bins = match self.reduced.entry(index).or_insert_with(|| {
            spectrum.measurement_layout()?;
            Bins::reduce(
                &spectrum.bins,
                spectrum.fundamental_bin,
                spectrum.point_count,
                spectrum.window,
            )
        }) {
            Ok(bins) => bins,
            Err(error) => return MeasureResult::failed(name, error),
        };
        // fixupFFTMeasure: a frequency names its nearest bin, and MAXFREQ
        // defaults to half the points.
        let bin = |frequency: Value| (frequency / spectrum.frequency_resolution).round() as i64;
        let min_index = min_freq.map(bin);
        let max_index = max_freq.map_or(bins.points / 2, bin);
        if min_freq
            .iter()
            .chain(max_freq)
            .any(|&f| !f.is_finite() || f < 0.0)
            || min_freq.zip(*max_freq).is_some_and(|(lo, hi)| lo > hi)
            || min_index.is_some_and(|lo| lo > bins.points / 2)
        {
            return MeasureResult::failed(name, "FFT measurement has an invalid frequency band");
        }
        let value = match metric {
            FftMetric::Enob => bins.enob(*bin_size),
            FftMetric::Sfdr => bins.sfdr(min_index, max_index, *bin_size),
            FftMetric::Snr => bins.snr(max_index),
            FftMetric::Sndr => bins.sndr(*bin_size),
            FftMetric::Thd => bins.thd_db(*harmonics, max_index),
        };
        MeasureResult::success(name, value)
    }
}

/// Whether a `.FFT` output and a measure's operand name the same signal.
fn same_output(output: &str, signal: &str) -> bool {
    fn squeeze(text: &str) -> impl Iterator<Item = char> + '_ {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .map(|character| character.to_ascii_uppercase())
    }
    squeeze(output).eq(squeeze(signal))
}

/// A spectrum's magnitudes from DC up, the bin of its first harmonic and
/// its point count, indexed as Xyce's FFTAnalysis indexes `mag_`.
struct Bins<'a> {
    bins: &'a [TransientFftBin],
    first_harmonic: i64,
    points: i64,
    noise: Value,
    distortion: Value,
    noise_and_distortion: Value,
    spur: Value,
}

impl<'a> Bins<'a> {
    /// Validate and accumulate the default metric bands in one pass.
    /// Custom bands use the same borrowed bins, without a scratch vector.
    fn reduce(
        bins: &'a [TransientFftBin],
        fundamental: usize,
        points: usize,
        window: FftWindow,
    ) -> Result<Self, String> {
        let mut stats = Self {
            bins,
            first_harmonic: fundamental as i64,
            points: points as i64,
            noise: 0.0,
            distortion: 0.0,
            noise_and_distortion: 0.0,
            spur: 0.0,
        };
        let carrier = bins
            .get(fundamental)
            .ok_or("FFT fundamental or frequency grid is unavailable")?
            .magnitude;
        let checked_magnitude = |index: usize, bin: &TransientFftBin| {
            if index != bin.index || !(0.0..Value::INFINITY).contains(&bin.magnitude) {
                return Err("FFT has missing, out-of-order or invalid bins");
            }
            Ok(bin.magnitude)
        };

        // Below the carrier every non-DC bin is noise. The same prefix
        // starts the SNDR sum, in exactly the same order.
        let mut scale = 0.0;
        for (index, bin) in bins.iter().enumerate().take(fundamental + 1) {
            let magnitude = checked_magnitude(index, bin)?;
            if (index > 0 || window != FftWindow::Rectangular) && magnitude > scale {
                scale = magnitude;
            }
            if index > 0 && index < fundamental && carrier > 0.0 {
                stats.noise += (magnitude / carrier).powi(2);
            }
        }
        stats.noise_and_distortion = stats.noise;

        // Above the carrier the largest magnitude is also the default
        // SFDR spur. Track the next harmonic to avoid a remainder per bin.
        let mut next_harmonic = 2 * fundamental;
        for (index, bin) in bins.iter().enumerate().skip(fundamental + 1) {
            let magnitude = checked_magnitude(index, bin)?;
            if carrier <= 0.0 {
                continue;
            }
            if magnitude > stats.spur {
                stats.spur = magnitude;
            }
            let power = (magnitude / carrier).powi(2);
            stats.noise_and_distortion += power;
            if index == next_harmonic {
                next_harmonic += fundamental;
                stats.distortion += power;
            } else {
                stats.noise += power;
            }
        }
        let scale = scale.max(stats.spur);
        if !crate::analysis::fourier::resolved_fundamental(carrier, scale, points) {
            return Err("FFT fundamental is zero or below numerical resolution".into());
        }
        Ok(stats)
    }

    fn magnitude(&self, index: i64) -> Value {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.bins.get(index))
            .map(|bin| bin.magnitude)
            .unwrap_or(0.0)
    }

    fn signal(&self) -> Value {
        self.magnitude(self.first_harmonic)
    }

    fn within_signal_bins(&self, index: i64, bin_size: usize) -> bool {
        index.abs_diff(self.first_harmonic) <= bin_size as u64
    }

    /// calculateSNDRforMeasFFT: the bins within `bin_size` of the first
    /// harmonic over every other bin above DC.
    fn sndr(&self, bin_size: usize) -> Value {
        if bin_size == 0 {
            return -20.0 * self.noise_and_distortion.sqrt().max(NOISE_FLOOR).log10();
        }
        let (mut signal, mut noise) = (0.0, 0.0);
        for index in 1..=self.points / 2 {
            let power = (self.magnitude(index) / self.signal()).powi(2);
            if self.within_signal_bins(index, bin_size) {
                signal += power;
            } else {
                noise += power;
            }
        }
        // Apply the reporting floor to a dimensionless ratio. A resolved
        // clean tone remains measurable even at sub-picovolt amplitudes.
        -20.0 * (noise / signal).sqrt().max(NOISE_FLOOR).log10()
    }

    /// calculateENOBforMeasFFT.
    fn enob(&self, bin_size: usize) -> Value {
        (self.sndr(bin_size) - 1.76) / 6.02
    }

    /// calculateSFDRforMeasFFT and getLowerLimforSFDR_: without MINFREQ the
    /// search starts at the first harmonic when MAXFREQ reaches it, and at
    /// the first bin otherwise.
    fn sfdr(&self, min_index: Option<i64>, max_index: i64, bin_size: usize) -> Value {
        if min_index.is_none() && max_index >= self.points / 2 && bin_size == 0 {
            return -20.0 * (self.spur / self.signal()).max(NOISE_FLOOR).log10();
        }
        let lower = match min_index {
            Some(index) => index,
            None if max_index >= self.first_harmonic => self.first_harmonic,
            None => 1,
        };
        let spur = (lower..=max_index.min(self.points / 2))
            .filter(|index| !self.within_signal_bins(*index, bin_size))
            .map(|index| self.magnitude(index))
            .fold(0.0, Value::max);
        -20.0 * (spur / self.signal()).max(NOISE_FLOOR).log10()
    }

    /// calculateSNR: the first harmonic over the bins that are neither its
    /// harmonics nor below `max_index`.
    fn snr(&self, max_index: i64) -> Value {
        let limit = max_index.max(self.first_harmonic);
        let noise = if limit >= self.points / 2 {
            self.noise
        } else {
            (1..=self.points / 2)
                .filter(|index| index % self.first_harmonic != 0 || *index > limit)
                .map(|index| (self.magnitude(index) / self.signal()).powi(2))
                .sum::<Value>()
        };
        -20.0 * noise.sqrt().max(NOISE_FLOOR).log10()
    }

    /// THD::getMeasureResult and calculateTHD: the harmonics up to
    /// `NBHARM` of them, or to `max_index` without it, over the first
    /// harmonic, in dB above the noise floor.
    fn thd_db(&self, harmonics: Option<i64>, max_index: i64) -> Value {
        let limit = match harmonics {
            None => max_index,
            Some(count)
                if count <= 0 || count.saturating_mul(self.first_harmonic) >= self.points / 2 =>
            {
                self.points / 2
            }
            Some(count) => count * self.first_harmonic,
        };
        let power = if limit >= self.points / 2 {
            self.distortion
        } else {
            (2..)
                .map(|order| order * self.first_harmonic)
                .take_while(|index| *index <= limit.min(self.points / 2))
                .map(|index| (self.magnitude(index) / self.signal()).powi(2))
                .sum::<Value>()
        };
        let ratio = power.sqrt();
        20.0 * ratio.max(NOISE_FLOOR).log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bands_include_harmonics_through_nyquist_at_any_scale() {
        for scale in [1.0, Value::from_bits(1)] {
            let bins = [9., 1., 1., 1., 2., 3., 4., 5., 1.]
                .into_iter()
                .enumerate()
                .map(|(index, value)| TransientFftBin {
                    index,
                    magnitude: value * scale,
                    real: value * scale,
                    imaginary: 0.,
                    frequency: index as Value,
                    phase_degrees: 0.,
                })
                .collect::<Vec<_>>();
            // The four carrier choices all have magnitude one in these
            // units. The remaining non-DC bins contribute 57 in total.
            for (carrier, distortion, spur) in
                [(1, 57., 5.), (2, 21., 5.), (3, 16., 5.), (8, 0., 0.)]
            {
                let stats = Bins::reduce(&bins, carrier, 16, FftWindow::Rectangular).unwrap();
                assert_eq!(stats.noise_and_distortion, 57.);
                assert_eq!(stats.distortion, distortion);
                assert_eq!(stats.noise, 57. - distortion);
                assert_eq!(stats.spur, spur * scale);
            }
        }
    }

    #[test]
    fn ratios_require_a_resolved_signal_even_when_a_default_is_supplied() {
        use crate::{Engine, Netlist, NoAbort};
        let deck = Netlist::parse(
            "FFT ratios\nV1 in 0 0\nR1 in 0 1k\n.tran 1u 2m\n\
             .fft V(in) np=32 format=unorm window=rect freq=1k\n\
             .meas fft distortion THD V(in)\n.meas fft dynamic SFDR V(in)\n\
             .meas fft noise SNR V(in)\n.meas fft combined SNDR V(in)\n\
             .meas fft bits ENOB V(in)\n.end\n",
        )
        .unwrap();
        let mut result = Engine::default().run_tran(&deck, 2e-3, 1e-6).unwrap();
        let ratios = |spectra: &[TransientFftResult]| {
            crate::analysis::evaluate_fft_measurements_with_abort(&deck, spectra, &NoAbort).unwrap()
        };
        let failed = ratios(&result.fft_results);
        assert_eq!(failed.len(), 5);
        let mut cached = Spectra::new(&result.fft_results);
        for statement in &deck.measurements {
            assert!(!cached.evaluate(statement).passed);
        }
        assert_eq!(cached.reduced.len(), 1);
        assert!(cached.reduced[&0].is_err());
        assert!(failed.iter().all(|m| !m.passed
            && m.raw_value.is_none()
            && m.error.as_deref().unwrap().contains("fundamental")));
        let mut guarded = deck.measurements[0].clone();
        guarded.default_value = Some(0.0);
        guarded.goal = Some(0.0);
        guarded.fail_value = Some(1.0);
        let unavailable = failed[0].clone().check_contract(&guarded);
        assert!(!unavailable.passed && unavailable.value.is_none());
        assert_eq!(unavailable.failure_limit, Some(1.0));
        assert_eq!(unavailable.expected, Some(0.0));
        for scale in [1e-200, 1.0, 1e200] {
            let bins = &mut result.fft_results[0].bins;
            bins[0].magnitude = 1e15 * scale;
            bins[2].magnitude = scale;
            bins[6].magnitude = 0.0;
            let clean = ratios(&result.fft_results);
            assert!(
                clean
                    .iter()
                    .all(|m| m.passed && m.value.unwrap().is_finite())
            );
            assert_eq!(clean[0].value, Some(-200.0));
            result.fft_results[0].window = FftWindow::Hann;
            assert!(ratios(&result.fft_results).iter().all(|m| !m.passed));
            result.fft_results[0].window = FftWindow::Rectangular;
            result.fft_results[0].bins[6].magnitude = scale * 0.1;
            let distorted = ratios(&result.fft_results);
            assert!((distorted[0].value.unwrap() + 20.0).abs() < 1e-12);
            let mut cached = Spectra::new(&result.fft_results);
            for (statement, expected) in deck.measurements.iter().zip(distorted) {
                assert_eq!(cached.evaluate(statement).value, expected.value);
            }
            assert_eq!(cached.reduced.len(), 1);
            let Ok(bins) = &cached.reduced[&0] else {
                panic!("missing reduction");
            };
            assert!(std::ptr::eq(
                bins.bins,
                result.fft_results[0].bins.as_slice()
            ));
        }
    }

    #[test]
    fn fft_measurement_limits_are_bounded_by_the_retained_bins() {
        use crate::{Engine, Netlist};
        let mut deck = Netlist::parse(
            "bands\nV1 in 0 SIN(0 1 1k)\nR1 in 0 1k\n.tran 1u 1m\n\
             .fft v(in) np=8 window=rect\n.meas fft s sfdr v(in)\n.end",
        )
        .unwrap();
        let run = Engine::default().run_tran(&deck, 1e-3, 1e-6).unwrap();
        let mut measurements = Spectra::new(&run.fft_results);
        let statement = &mut deck.measurements[0];
        for (start, valid) in [
            (None, true),
            (Some(0.), true),
            (Some(5e3), false),
            (Some(-1.), false),
            (Some(Value::NAN), false),
        ] {
            let MeasureType::FftMetric {
                bin_size, min_freq, ..
            } = &mut statement.measure_type
            else {
                unreachable!()
            };
            *bin_size = usize::MAX;
            *min_freq = start;
            let result = measurements.evaluate(statement);
            assert_eq!(result.passed, valid);
            if valid {
                assert_eq!(result.value, Some(200.));
            }
        }
    }

    #[test]
    fn missing_history_or_bins_cannot_measure_as_the_distortion_floor() {
        use crate::analysis::transient::TransientFftStatus;
        use crate::{Engine, Netlist, NoAbort};
        let deck = Netlist::parse(
            "FFT history\nV1 in 0 SIN(0 1 1k)\nR1 in 0 1k\n.tran 1u 2m\n\
             .fft V(in) np=32 format=unorm window=rect freq=1k\n\
             .meas fft distortion THD V(in)\n.end\n",
        )
        .unwrap();
        let measure = |spectrum: &TransientFftResult| {
            crate::analysis::evaluate_fft_measurements_with_abort(
                &deck,
                std::slice::from_ref(spectrum),
                &NoAbort,
            )
            .unwrap()
            .remove(0)
        };
        let mut result = Engine::default().run_tran(&deck, 2e-3, 1e-6).unwrap();
        let fft = &mut result.fft_results[0];
        assert!(measure(fft).passed);
        fft.bins[1].index = 0;
        assert!(!measure(fft).passed);
        fft.bins.clear();
        fft.metrics = None;
        assert!(!measure(fft).passed);
        fft.status = TransientFftStatus::IncompleteHistory {
            available_start: 1e-3,
            available_stop: 2e-3,
        };
        fft.validate_status().unwrap();
        let failure = measure(fft);
        assert!(!failure.passed && failure.value.is_none() && failure.raw_value.is_none());
        assert!(failure.error.unwrap().contains("incomplete history"));
    }

    /// Xyce 7.10's own report for a `.FFT V(4) NP=16 WINDOW=HANN FREQ=2` of
    /// a constant (MEASURE_FFT ENOBTest): the normalized magnitudes it
    /// prints, with the first harmonic in bin 2, give its THD, SNDR, ENOB,
    /// SNR and SFDR lines.
    #[test]
    fn a_second_bin_first_harmonic_gives_xyces_figures() {
        let magnitudes = [
            9.140524e-01,
            1.0,
            4.715437e-02,
            1.650298e-02,
            8.155536e-03,
            4.516010e-03,
            2.487983e-03,
            1.118726e-03,
            0.0,
        ];
        let values = magnitudes
            .into_iter()
            .enumerate()
            .map(|(index, magnitude)| TransientFftBin {
                index,
                magnitude,
                real: magnitude,
                imaginary: 0.0,
                frequency: index as Value,
                phase_degrees: 0.0,
            })
            .collect::<Vec<_>>();
        let bins = Bins::reduce(&values, 2, 16, FftWindow::Rectangular).unwrap();
        let close = |value: Value, xyce: Value| (value - xyce).abs() <= 1.0e-5 * xyce.abs();
        assert!(
            close(bins.thd_db(None, 8), -1.485493e1),
            "{}",
            bins.thd_db(None, 8)
        );
        assert!(close(bins.sndr(0), -2.653115e1), "{}", bins.sndr(0));
        assert!(close(bins.enob(0), -4.699527), "{}", bins.enob(0));
        assert!(close(bins.snr(8), -2.653084e1), "{}", bins.snr(8));
        assert!(
            close(bins.sfdr(None, 8, 0), 9.119191),
            "{}",
            bins.sfdr(None, 8, 0)
        );
        // NBHARM=1 counts no harmonic, so THD sits on the noise floor; a
        // MAXFREQ at the first harmonic makes every other bin noise.
        assert!(close(bins.thd_db(Some(1), 8), -200.0));
        assert!(close(bins.snr(2), bins.sndr(0)));
    }
}
