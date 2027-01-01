//! Validate complete retained analyses and reconcile their independently versioned evidence.

use super::*;
use std::collections::HashSet;
mod distortion;
mod pxf;

/// Whether `values` are the samples `expected`. A stored curve that cannot be read now, its
/// store still being checked when a project opens say, is judged by its length: whoever shows
/// the result validates it again once the curve reads.
pub(super) fn holds_samples(values: &crate::waveform::WaveformValues, expected: &[f64]) -> bool {
    if values.can_be_read() {
        *values == *expected
    } else {
        values.len() == expected.len()
    }
}

impl<W: AsRef<RetainedWaveform>> AnalysisResult<W> {
    /// Whether `name` is a waveform a saved derived expression materialized.
    fn is_saved_expression(&self, name: &str) -> bool {
        self.saved_output_receipts.iter().any(|receipt| {
            receipt.output_kind == crate::saved_output::SavedOutputKind::DerivedExpression
                && receipt
                    .status
                    .materialized_waveforms()
                    .any(|(waveform, _)| waveform == name)
        })
    }

    /// Validate relationships between independently versioned retained fields.
    /// Historical analyses may legitimately lack a newer payload; when both
    /// fields exist they must describe one coherent execution.
    pub fn validate_retained_evidence(&self) -> Result<(), String> {
        self.validate_native_scalar_units()?;
        if let Some(checkpoint) = &self.transient_checkpoint {
            checkpoint.validate_for(self)?;
        }
        let retained_basis = self
            .result_payload
            .as_ref()
            .map(AnalysisResultPayload::retained_waveform_basis)
            .transpose()?
            .flatten();
        self.validate_saved_output_receipts(retained_basis.as_deref())?;
        if let Some(quality) = &self.convergence {
            quality.validate()?;
        }
        if let Some(source) = &self.import_source {
            source.validate()?;
            if let Some(coordinate) = &source.coordinate {
                coordinate.validate_domain(self.analysis_type)?;
            }
            if self.provenance.is_some() || !self.saved_output_receipts.is_empty() {
                return Err(
                    "imported results cannot carry native prepared-task or saved-output receipts"
                        .to_owned(),
                );
            }
        }
        let mut waveform_names = HashSet::with_capacity(self.waveforms.len());
        for waveform in self.waveforms.iter().map(AsRef::as_ref) {
            let name = waveform.name.trim();
            if name.is_empty() || waveform.name.chars().any(char::is_control) {
                return Err("a signal needs a name without control characters".to_owned());
            }
            if !waveform_names.insert(waveform.name.as_str()) {
                return Err(format!("signal name '{}' appears twice", waveform.name));
            }
            if waveform.x.len() != waveform.y.len() {
                return Err(format!(
                    "signal '{}' has {} coordinates but {} values",
                    waveform.name,
                    waveform.x.len(),
                    waveform.y.len()
                ));
            }
            // A stored run's rows were checked as its run ended; reading them here would read
            // the whole run, and a segment deleted outside RSpice reads none. What compares a
            // curve with the evidence beside it reads it, once it can be read.
            let stored = waveform.x.is_stored() || waveform.y.is_stored();
            if let (Some(x), Some(y)) = (waveform.x.in_memory(), waveform.y.in_memory())
                && (x.iter().any(|value| !value.is_finite())
                    || y.iter().any(|value| value.is_infinite()))
            {
                return Err(format!(
                    "signal '{}' has a non-finite coordinate or an infinite value",
                    waveform.name
                ));
            }
            // Imported adapters explicitly admit unavailable source samples.
            // Native derived PXF delay gaps must be reproducible from finite
            // retained transfer samples, and a distortion ratio's from the
            // responses it is made of. A saved expression is undefined where
            // its arithmetic is (a division by zero, the logarithm of zero or a
            // negative, an operand's own gap) and holds a gap there, as
            // Spectre's and ADS's calculators leave one. An analysis that did
            // not finish holds what the live plot drew, which breaks its trace
            // where it let points go. A solver NaN in a finished result is
            // still invalid.
            if self.import_source.is_none()
                && self.success
                && !stored
                && waveform.has_missing_samples()
                && !pxf::verified_group_delay(self, waveform)
                && !distortion::verified_gaps(self, waveform)
                && !self.is_saved_expression(&waveform.name)
            {
                return Err(format!(
                    "signal '{}' has a missing sample that neither an import nor a derived calculation explains",
                    waveform.name
                ));
            }
            if waveform
                .unit
                .as_ref()
                .is_some_and(|unit| unit.trim().is_empty() || unit.chars().any(char::is_control))
            {
                return Err(format!(
                    "signal '{}' has an invalid engineering unit",
                    waveform.name
                ));
            }
            if let Some(complex) = &waveform.complex {
                if complex.source_name.trim().is_empty()
                    || complex.source_name.chars().any(char::is_control)
                {
                    return Err(format!(
                        "signal '{}' has an invalid complex-source name",
                        waveform.name
                    ));
                }
                if complex.real.len() != waveform.x.len() || complex.imag.len() != waveform.x.len()
                {
                    return Err(format!(
                        "signal '{}' complex components do not match its {} coordinates",
                        waveform.name,
                        waveform.x.len()
                    ));
                }
                // Stored components were checked as their run ended, as stored samples are.
                let components = complex.real.in_memory().zip(complex.imag.in_memory());
                if let Some((real, imag)) = components
                    && real.iter().chain(imag).any(|value| value.is_infinite())
                {
                    return Err(format!(
                        "signal '{}' has a non-finite complex component",
                        waveform.name
                    ));
                }
                if let (Some((real, imag)), Some(y)) = (components, waveform.y.in_memory())
                    && real.iter().zip(imag).zip(y).any(|((real, imag), value)| {
                        real.is_nan() != imag.is_nan() || real.is_nan() != value.is_nan()
                    })
                {
                    return Err(format!(
                        "signal '{}' has real and imaginary parts missing at different samples",
                        waveform.name
                    ));
                }
            }
        }

        let valid_text =
            |text: &str| !text.trim().is_empty() && !text.chars().any(char::is_control);
        if let Some(dc_op) = &self.dc_op {
            if let Some(power) = &dc_op.power {
                power.validate()?;
            }
            for (group, values) in [
                ("node voltage", dc_op.node_voltages.as_slice()),
                ("branch current", dc_op.branch_currents.as_slice()),
                ("device power", dc_op.power_dissipation.as_slice()),
            ] {
                let mut names = HashSet::with_capacity(values.len());
                for value in values {
                    if !valid_text(&value.name) || !valid_text(&value.unit) {
                        return Err(format!(
                            "each {group} needs a valid name and engineering unit"
                        ));
                    }
                    if !names.insert(value.name.as_str()) {
                        return Err(format!("{group} '{}' appears twice", value.name));
                    }
                    if !value.value.is_finite() {
                        return Err(format!("{group} '{}' has a non-finite value", value.name));
                    }
                }
            }
        }
        if let Some(report) = &self.device_op {
            if !report.labels_resolve() {
                return Err("device operating-point labels do not resolve".to_owned());
            }
            let mut devices = HashSet::with_capacity(report.entries.len());
            for entry in &report.entries {
                if !valid_text(&entry.name) || !devices.insert(entry.name.as_str()) {
                    return Err(format!(
                        "device operating-point name '{}' is invalid or appears twice",
                        entry.name
                    ));
                }
                if entry.params.iter().any(|(_, value)| !value.is_finite()) {
                    return Err(format!(
                        "device operating-point entry '{}' has a non-finite value",
                        entry.name
                    ));
                }
            }
        }
        if let Some(noise) = &self.noise_summary {
            if let Some(quantity) = noise.input_quantity
                && (self.waveforms.iter().map(AsRef::as_ref).any(|wave| {
                    wave.name == "inoise" && wave.unit.as_deref() != Some(quantity.density_unit())
                }) || (noise.noise_figure.is_some()
                    && quantity != rspice_core::analysis::noise::NoiseInputQuantity::Voltage))
            {
                return Err("Noise input quantity disagrees with the noise results".into());
            }
            if let Some(conversion) = &noise.conversion {
                conversion.validate(noise.band)?;
                if let Some(sampling) = &conversion.sampling {
                    let timing = sampling.request.is_timing();
                    let unit = if timing { "s²/Hz" } else { "V²/Hz" };
                    if self.analysis_type != AnalysisType::Pnoise
                        || noise.noise_figure.is_some()
                        || (timing && noise.total_rms.is_some())
                        || self
                            .waveforms
                            .iter()
                            .map(AsRef::as_ref)
                            .filter(|wave| wave.name == "onoise" || wave.name.starts_with("noise("))
                            .any(|wave| wave.unit.as_deref() != Some(unit))
                    {
                        return Err("Sampled noise units or result family disagree with the sampling settings".into());
                    }
                }
                if conversion.input_source.trim().is_empty()
                    && (self.analysis_type == AnalysisType::Hbnoise
                        || self
                            .waveforms
                            .iter()
                            .map(AsRef::as_ref)
                            .any(|wave| wave.name == "inoise"))
                {
                    return Err("Input-referred periodic noise needs its input source".into());
                }
                if !matches!(
                    self.analysis_type,
                    AnalysisType::Hbnoise | AnalysisType::Pnoise
                ) {
                    return Err("Conversion channels require a periodic-noise result".into());
                }
                if noise
                    .noise_figure
                    .as_ref()
                    .is_some_and(|figure| figure.input_source != conversion.input_source)
                {
                    return Err(
                        "Noise figure and conversion channels have different input sources".into(),
                    );
                }
                if self.waveforms.is_empty()
                    || self
                        .waveforms
                        .iter()
                        .map(AsRef::as_ref)
                        .any(|wave| wave.x.can_be_read() && wave.x.ends() != Some(noise.band))
                {
                    return Err("Periodic-noise curves must cover their offset band".into());
                }
            }
            if let Some(figure) = &noise.noise_figure {
                figure.validate()?;
                let mut curves = self
                    .waveforms
                    .iter()
                    .map(AsRef::as_ref)
                    .filter(|wave| wave.name == "Noise figure (SSB)");
                let matches = curves.next().is_some_and(|wave| {
                    wave.unit.as_deref() == Some("dB")
                        && holds_samples(&wave.x, &figure.frequencies)
                        && holds_samples(&wave.y, &figure.decibels)
                });
                if self.analysis_type != AnalysisType::Hbnoise
                    || !matches
                    || curves.next().is_some()
                {
                    return Err("Noise figure must match its HBNOISE decibel curve".into());
                }
                if noise.band
                    != (
                        *figure.frequencies.first().unwrap(),
                        *figure.frequencies.last().unwrap(),
                    )
                {
                    return Err("Noise figure does not cover the noise band".into());
                }
            }
            if !noise.band.0.is_finite()
                || !noise.band.1.is_finite()
                || noise.band.0 < 0.0
                || noise.band.1 < noise.band.0
                || noise
                    .total_rms
                    .is_some_and(|value| !value.is_finite() || value < 0.0)
                || noise
                    .input_rms
                    .is_some_and(|value| !value.is_finite() || value < 0.0)
            {
                return Err("noise summary has an invalid band or RMS total".to_owned());
            }
            let mut contributors = HashSet::with_capacity(noise.rows.len());
            for row in &noise.rows {
                if !valid_text(&row.device)
                    || !valid_text(&row.mechanism)
                    || !row.power.is_finite()
                    || row.power < 0.0
                    || !row.share_pct.is_finite()
                    || !(0.0..=100.0).contains(&row.share_pct)
                    || !contributors.insert((row.device.as_str(), row.mechanism.as_str()))
                {
                    return Err(format!(
                        "noise contribution '{} / {}' is invalid or appears twice",
                        row.device, row.mechanism
                    ));
                }
            }
        }
        let mut measurement_names = HashSet::with_capacity(self.measurements.len());
        for measurement in &self.measurements {
            if let Some(units) = &measurement.units {
                units.validate()?;
            }
            if !valid_text(&measurement.name)
                || !measurement_names.insert(measurement.name.as_str())
            {
                return Err(format!(
                    "measurement name '{}' is invalid or appears twice",
                    measurement.name
                ));
            }
            // A measured value need not be finite: the level in decibels of a node with no
            // signal is minus infinite, and a ratio with nothing below the line has no value.
            // Such a value passes no FAILVALUE limit, and a goal or a tolerance that is no
            // number is met by none.
            let unbounded = |value: Option<f64>| value.is_some_and(|value| !value.is_finite());
            let contract_fails = unbounded(measurement.expected)
                || unbounded(measurement.tolerance)
                || measurement.tolerance.is_some_and(|value| value < 0.0)
                || (measurement.failure_limit.is_some() && unbounded(measurement.raw_value));
            if unbounded(measurement.failure_limit)
                || unbounded(measurement.event_axis)
                || (measurement.passed
                    && (contract_fails
                        || measurement.value.is_none()
                        || measurement.error.is_some()))
            {
                return Err(format!(
                    "measurement '{}' has contradictory or non-finite values",
                    measurement.name
                ));
            }
            if measurement.value.is_some() != measurement.raw_value.is_some() {
                return Err(format!(
                    "measurement '{}' must have a raw value exactly when it has a published value",
                    measurement.name
                ));
            }
            let expected_exceeded = match (measurement.raw_value, measurement.failure_limit) {
                (Some(raw_value), Some(limit)) => raw_value.abs() >= limit,
                _ => false,
            };
            if measurement.failure_limit_exceeded != expected_exceeded {
                return Err(format!(
                    "measurement '{}' FAILVALUE verdict does not match abs(raw_value) >= failure_limit",
                    measurement.name
                ));
            }
            if measurement.failure_limit_exceeded && measurement.passed {
                return Err(format!(
                    "measurement '{}' cannot pass after its FAILVALUE limit was reached",
                    measurement.name
                ));
            }
        }

        if let Some(metadata) = &self.family_metadata {
            metadata.validate_for(self.analysis_type)?;
        }
        if let Some(payload) = &self.result_payload {
            payload.validate_for(self.analysis_type)?;
        }
        self.validate_retained_display_basis(retained_basis.as_deref())?;
        if let Some(AnalysisResultPayload::DcSweep { evidence }) = &self.result_payload {
            evidence.validate_retained_traces(self.waveforms.iter().map(AsRef::as_ref).map(
                |trace| crate::dc_sweep::DcTraceView {
                    name: &trace.name,
                    unit: trace.unit.as_deref(),
                    x: crate::dc_sweep::DcAxis::Retained(&trace.x),
                    sample_count: trace.y.len(),
                    complex: trace.complex.is_some(),
                },
            ))?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests;
