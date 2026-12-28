//! Recomputing the spectrum when its inputs change.

use std::sync::Arc;

use super::super::data::{FftData, SpectrumAnalysis, SpectrumTransform};
use super::super::pipeline::{
    FftInputError, FftInputOptions, FftInputPolicy, FftTimeWindow, MAX_REFERENCE_RESAMPLE_POINTS,
    MIN_FFT_SAMPLES, PreparedFftInput,
};
use super::*;
impl FftState {
    /// Load and analyze calibrated spectrum fixtures for viewer integration tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn load_data(&mut self, mut data: FftData) {
        data.convert_normalization(self.normalization)
            .expect("finite imported FFT fixture normalization");
        let analysis = SpectrumAnalysis::analyze(&data, self.num_harmonics)
            .expect("finite imported FFT fixture analysis");
        self.data = Some(data);
        self.analysis = Some(analysis);
        self.source_cache = None;
        self.last_error = None;
        self.mark_spectrum_changed();
    }

    /// Load prepared uniformly sampled source and compute FFT using current settings.
    pub fn load_prepared_input(&mut self, input: PreparedFftInput) -> Result<(), FftFailure> {
        if self.selected_source.is_none() {
            self.selected_source = Some(input.name.clone());
        }
        self.source_cache = Some(FftSourceCache {
            name: input.name,
            unit: input.unit,
            // Moving the existing Vec avoids Arc<[T]>'s second large copy.
            samples: Arc::new(input.samples),
            sample_rate: input.sample_rate,
            record: (input.record.start, input.record.end),
            dc_level: input.dc_level,
        });
        self.sync_sample_count_control_value();
        self.recompute_from_source()
    }

    /// Select preferred source trace name.
    pub fn set_selected_source(&mut self, source_name: Option<String>) {
        self.selected_source = source_name;
    }

    /// The reader asked for the spectrum of `source` from its trace's menu.
    /// The sheet keeps the choice in its view when it next draws, and until
    /// then the spectrum on hand is of it.
    pub fn choose_source_from_trace(&mut self, source: String) {
        self.choose_source(Some(source.clone()));
        self.selected_source = Some(source.clone());
        self.unkept_choice = Some(source);
    }

    /// The source chosen from a trace's menu that the view has not kept,
    /// taken so it is kept once.
    pub fn take_unkept_choice(&mut self) -> Option<String> {
        self.unkept_choice.take()
    }

    /// The signal the spectrum transforms: the reader's choice, else the
    /// first voltage plotted.
    pub fn source(&self) -> Option<&str> {
        self.source_choice
            .as_deref()
            .or(self.default_source.as_deref())
    }

    /// Follow the first voltage plotted, when the reader chose no source.
    /// When it changes, the spectrum of the one before is dropped, so the
    /// sheet prepares this one; the first one seen is the one the spectrum
    /// was prepared from.
    pub fn set_default_source(&mut self, source: Option<String>) {
        if self.default_source == source {
            return;
        }
        if self.source_choice.is_none() && self.default_source.is_some() {
            self.clear();
        }
        self.default_source = source;
    }

    /// Transform the signal the reader chose, or the first voltage plotted
    /// for `None`. A spectrum of another signal is dropped, so the sheet
    /// prepares this one.
    pub fn choose_source(&mut self, source: Option<String>) {
        let before = self.source().map(str::to_owned);
        self.source_choice = source;
        if self.source() != before.as_deref() {
            self.clear();
        }
    }

    /// Change the displayed amplitude convention and recompute all dependent
    /// metrics from the same prepared time-domain source. Imported test data
    /// without a retained source is converted in place instead.
    pub fn set_normalization(
        &mut self,
        normalization: SpectrumNormalization,
    ) -> Result<(), FftFailure> {
        if self.normalization == normalization && self.has_data() {
            return Ok(());
        }
        self.normalization = normalization;
        if self.source_cache.is_some() {
            return self.recompute_from_source();
        }
        let measurement = self.measurement();
        let Some(data) = self.data.as_mut() else {
            return Ok(());
        };
        let result = match data.convert_normalization(normalization) {
            Ok(()) => SpectrumAnalysis::measure(data, &measurement).map_err(FftFailure::from),
            Err(error) => Err(error.into()),
        };
        match result {
            Ok(analysis) => {
                self.analysis = Some(analysis);
                self.last_error = None;
                self.mark_spectrum_changed();
                Ok(())
            }
            Err(error) => {
                self.data = None;
                self.analysis = None;
                self.last_error = Some(error.clone());
                self.mark_spectrum_changed();
                Err(error)
            }
        }
    }

    /// Active FFT input pipeline policy.
    pub fn input_policy(&self) -> FftInputPolicy {
        self.input_fidelity.input_policy()
    }

    /// Build pipeline input options for a source timeline.
    pub fn input_options_for_waveform(&self) -> FftInputOptions {
        self.input_options_for_bounds(None)
    }

    /// Build pipeline input options from source bounds.
    pub fn input_options_for_bounds(&self, _source_bounds: Option<(f64, f64)>) -> FftInputOptions {
        let time_window = if self.time_window_auto {
            None
        } else {
            Some(FftTimeWindow::new(
                self.time_window_start,
                self.time_window_end,
            ))
        };

        let (target_samples, target_rate) = match (self.sample_count_auto, self.sample_rate) {
            (true, _) => (None, None),
            (false, Some(rate)) => (None, Some(rate)),
            (false, None) => (Some(self.sample_count), None),
        };

        FftInputOptions::with_policy(self.input_policy())
            .with_time_window(time_window)
            .with_target_samples(target_samples)
            .with_target_rate(target_rate)
            .with_resampling(self.resampling)
    }

    /// Keep the UI `N` control value synchronized with the effective FFT input.
    ///
    /// - In auto mode, mirror the prepared source sample count (when available).
    /// - In manual mode, clamp to valid FFT bounds.
    pub fn sync_sample_count_control_value(&mut self) {
        if self.sample_count_auto {
            if let Some(sample_len) = self
                .source_cache
                .as_ref()
                .map(|source| source.samples.len())
            {
                self.sample_count =
                    sample_len.clamp(MIN_FFT_SAMPLES, MAX_REFERENCE_RESAMPLE_POINTS);
            }
        } else {
            self.sample_count = self
                .sample_count
                .clamp(MIN_FFT_SAMPLES, MAX_REFERENCE_RESAMPLE_POINTS);
        }
    }

    /// Recompute FFT data from cached source using current window.
    pub fn recompute_from_source(&mut self) -> Result<(), FftFailure> {
        let Some(source) = self.source_cache.as_ref() else {
            return Ok(());
        };
        let transform = SpectrumTransform {
            window: self.window,
            normalization: self.normalization,
            padding: self.padding.max(1) as usize,
            averages: self.averages.max(1) as usize,
        };
        let measurement = self.measurement();
        // Padding only draws the spectrum on a finer grid: between the
        // record's own bins a coherent tone's window sidelobes show, which
        // are not noise. The figures are measured on the record's own grid.
        let measured = |data: &FftData| -> Result<SpectrumAnalysis, FftFailure> {
            if transform.padding == 1 {
                return SpectrumAnalysis::measure(data, &measurement).map_err(FftFailure::from);
            }
            let record = FftData::from_record(
                &source.name,
                &source.samples,
                source.sample_rate,
                &SpectrumTransform {
                    padding: 1,
                    ..transform
                },
            )?;
            SpectrumAnalysis::measure(&record, &measurement).map_err(FftFailure::from)
        };
        let result = FftData::from_record(
            &source.name,
            &source.samples,
            source.sample_rate,
            &transform,
        )
        .map_err(FftFailure::from)
        .and_then(|data| measured(&data).map(|analysis| (data, analysis)));
        match result {
            Ok((data, analysis)) => {
                self.data = Some(data);
                self.analysis = Some(analysis);
                self.last_error = None;
                self.mark_spectrum_changed();
                Ok(())
            }
            Err(error) => {
                self.data = None;
                self.analysis = None;
                self.last_error = Some(error.clone());
                self.mark_spectrum_changed();
                Err(error)
            }
        }
    }

    /// Record a fail-closed input-preparation error transactionally.
    pub fn record_input_error(&mut self, error: FftInputError) {
        self.data = None;
        self.analysis = None;
        self.source_cache = None;
        self.last_error = Some(error.into());
        self.mark_spectrum_changed();
    }

    /// Record an unexpected asynchronous worker termination transactionally.
    pub fn record_worker_disconnect(&mut self) {
        self.data = None;
        self.analysis = None;
        self.source_cache = None;
        self.last_error = Some(FftFailure::WorkerDisconnected);
        self.mark_spectrum_changed();
    }

    /// Clear data
    pub fn clear(&mut self) {
        self.data = None;
        self.analysis = None;
        self.source_cache = None;
        self.last_error = None;
        self.mark_spectrum_changed();
    }

    /// Whether the complete spectrum-and-analysis transaction is ready.
    pub fn has_data(&self) -> bool {
        self.data.is_some() && self.analysis.is_some() && self.last_error.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fft::data::SpectrumNormalization;

    #[test]
    fn normalization_change_recomputes_spectrum_metrics_and_revision() {
        let samples = (0..64)
            .map(|index| (index as f64 * std::f64::consts::TAU / 8.0).sin())
            .collect::<Vec<_>>();
        let input = PreparedFftInput {
            name: "V(out)".to_owned(),
            unit: "V".to_owned(),
            samples,
            sample_rate: 64.0,
            original_count: 64,
            decimation_factor: 1,
            dc_level: 0.0,
            record: crate::fft::pipeline::FftTimeWindow::new(0.0, 1.0),
        };
        let mut state = FftState::default();
        state
            .load_prepared_input(input)
            .expect("finite qualified normalization fixture");
        let rms_level = state
            .analysis
            .as_ref()
            .and_then(|analysis| analysis.fundamental_db)
            .unwrap();
        let revision = state.spectrum_revision();

        state
            .set_normalization(SpectrumNormalization::Peak)
            .expect("representable normalization change");

        let peak_level = state
            .analysis
            .as_ref()
            .and_then(|analysis| analysis.fundamental_db)
            .unwrap();
        assert_eq!(
            state.data.as_ref().unwrap().normalization,
            SpectrumNormalization::Peak
        );
        assert!(state.spectrum_revision() > revision);
        assert!((peak_level - rms_level - 3.010_299_956_639_812).abs() < 1.0e-9);
    }

    #[test]
    fn failed_rebuild_clears_stale_spectrum_and_retains_typed_diagnostic() {
        let valid = PreparedFftInput {
            name: "V(valid)".to_owned(),
            unit: "V".to_owned(),
            samples: vec![0.0; 16],
            sample_rate: 16.0,
            original_count: 16,
            decimation_factor: 1,
            dc_level: 0.0,
            record: crate::fft::pipeline::FftTimeWindow::new(0.0, 1.0),
        };
        let mut state = FftState::default();
        state
            .load_prepared_input(valid.clone())
            .expect("finite qualified source");
        assert!(state.data.is_some());
        assert!(state.analysis.is_some());
        assert!(state.last_error.is_none());

        let mut invalid = valid.clone();
        invalid.name = "V(invalid)".to_owned();
        invalid.samples[7] = f64::NAN;
        assert!(matches!(
            state.load_prepared_input(invalid),
            Err(FftFailure::Build(FftBuildError::NonFiniteInputSample {
                index: 7,
                ..
            }))
        ));
        assert!(state.data.is_none());
        assert!(state.analysis.is_none());
        assert!(matches!(
            state.last_error,
            Some(FftFailure::Build(FftBuildError::NonFiniteInputSample {
                index: 7,
                ..
            }))
        ));

        state
            .load_prepared_input(valid)
            .expect("a later valid build recovers");
        assert!(state.data.is_some());
        assert!(state.analysis.is_some());
        assert!(state.last_error.is_none());
    }

    #[test]
    fn input_failure_is_transactional_and_a_valid_retry_clears_it() {
        let mut state = FftState::default();
        state.record_input_error(FftInputError::LengthMismatch {
            time_count: 17,
            value_count: 16,
        });
        assert!(!state.has_data());
        assert!(state.source_cache.is_none());
        assert!(matches!(
            state.last_error,
            Some(FftFailure::Input(FftInputError::LengthMismatch {
                time_count: 17,
                value_count: 16
            }))
        ));

        state
            .load_prepared_input(PreparedFftInput {
                name: "V(recovered)".to_owned(),
                unit: "V".to_owned(),
                samples: vec![0.0; 16],
                sample_rate: 16.0,
                original_count: 16,
                decimation_factor: 1,
                dc_level: 0.0,
                record: crate::fft::pipeline::FftTimeWindow::new(0.0, 1.0),
            })
            .expect("valid preparation recovers after an input failure");
        assert!(state.has_data());
        assert!(state.last_error.is_none());
    }

    #[test]
    fn analysis_failure_is_transactional_retains_source_and_recovers() {
        let samples = (0..64)
            .map(|index| (index as f64 * std::f64::consts::TAU / 8.0).sin())
            .collect::<Vec<_>>();
        let mut state = FftState::default();
        state
            .load_prepared_input(PreparedFftInput {
                name: "V(out)".to_owned(),
                unit: "V".to_owned(),
                samples,
                sample_rate: 64.0,
                original_count: 64,
                decimation_factor: 1,
                dc_level: 0.0,
                record: crate::fft::pipeline::FftTimeWindow::new(0.0, 1.0),
            })
            .expect("valid spectrum-analysis fixture");
        assert!(state.has_data());

        state.num_harmonics = 0;
        assert!(matches!(
            state.recompute_from_source(),
            Err(FftFailure::Analysis(
                SpectrumAnalysisError::InvalidHarmonicOrder { value: 0, .. }
            ))
        ));
        assert!(state.data.is_none());
        assert!(state.analysis.is_none());
        assert!(state.source_cache.is_some());
        assert!(matches!(
            state.last_error,
            Some(FftFailure::Analysis(
                SpectrumAnalysisError::InvalidHarmonicOrder { value: 0, .. }
            ))
        ));
        assert!(!state.has_data());

        state.num_harmonics = 1;
        state
            .recompute_from_source()
            .expect("valid harmonic order retries the retained source");
        assert!(state.has_data());
        assert!(state.last_error.is_none());
    }

    #[test]
    fn readiness_requires_a_complete_error_free_transaction() {
        let data = crate::fft::spectrum_fixture(
            "fixture",
            &[0.0, 1.0, 2.0],
            &[0.0, 1.0, 0.0],
            &[0.0, 0.0, 0.0],
            4.0,
            crate::fft::data::SpectrumNormalization::Peak,
        );
        let mut state = FftState {
            data: Some(data),
            ..Default::default()
        };
        assert!(!state.has_data(), "a curve without metrics is not ready");

        state.data = None;
        state.analysis = Some(SpectrumAnalysis::default());
        assert!(!state.has_data(), "metrics without a curve are not ready");

        state.data = Some(crate::fft::spectrum_fixture(
            "fixture",
            &[0.0, 1.0, 2.0],
            &[0.0, 1.0, 0.0],
            &[0.0, 0.0, 0.0],
            4.0,
            crate::fft::data::SpectrumNormalization::Peak,
        ));
        state.last_error = Some(FftFailure::WorkerDisconnected);
        assert!(!state.has_data(), "a retained failure revokes readiness");

        state.last_error = None;
        assert!(state.has_data());
    }
}
