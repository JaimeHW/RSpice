//! A selected spectrum is a view of an existing transform. Keep original
//! identities, calibration and bin indices. Never recompute metrics on a slice
//! or let a slice enter the full-transform reader.
use super::*;
use crate::cli::{ConvertArgs, NumericBound};
use crate::commands::export_table::QuantityIndex;
use rspice_core::ResourceLimits;
use serde_json::{Value, json};

const SCHEMA: &str = "rspice.fft.subset";
const ANALYSIS: &str = "fft-subset";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Subset<S> {
    schema: String,
    schema_version: u32,
    analysis: String,
    partial: bool,
    parent_analysis_id: String,
    coordinate: Option<FftRawCoordinate>,
    original_result_count: usize,
    results: Vec<Selected<S>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Selected<S> {
    original: FftRawMetadataResult,
    original_bin_count: usize,
    first_bin: usize,
    last_bin: usize,
    spectrum: S,
}

impl NumericJsonDocument for Subset<Spectrum> {}

fn invalid(message: impl Into<String>) -> CliError {
    CliError::InvalidArgument {
        message: message.into(),
        suggestion: Some(
            "use a unique FFT request ID and a frequency window containing a bin".into(),
        ),
    }
}

// Check the physical calibration independently of the selected bins. The
// reader budgets the original window lengths before doing this linear work.
fn calibration(path: &Path, o: &FftRawMetadataResult) -> Result<(), CliError> {
    let sampling = &o.sampling;
    let duration = sampling.stop_time_s - sampling.start_time_s;
    let t = &o.transform;
    let bad = || {
        conversion_error(
            path,
            format!("invalid FFT calibration for '{}'", o.analysis_id),
        )
    };
    let resolution = 1. / duration;
    if duration <= 0.
        || !duration.is_finite()
        || !resolution.is_finite()
        || sampling.start_time_s < 0.
        || !fft_values_close(
            sampling.sample_interval_s,
            duration / sampling.point_count as f64,
        )
        || !fft_values_close(t.frequency_resolution_hz, resolution)
    {
        return Err(bad());
    }
    let mode = match t.mode.as_str() {
        "hspice_compatible" => XyceFftMode::HspiceCompatible,
        "spectre_compatible" => XyceFftMode::SpectreCompatible,
        _ => return Err(bad()),
    };
    let gain = rspice_core::engine::transient_fft_window_coherent_gain_with_alpha(
        parse_window(&t.window).ok_or_else(bad)?,
        t.alpha,
        mode,
        sampling.point_count,
        &crate::abort::ProcessAbort,
    )
    .map_err(|e| {
        if matches!(e, rspice_core::SimulationError::Aborted) {
            CliError::Interrupted
        } else {
            bad()
        }
    })?;
    if !fft_values_close(gain, t.coherent_gain) {
        return Err(bad());
    }
    Ok(())
}

impl FftBundle {
    fn selection(&self, wanted: &[String]) -> Result<Vec<bool>, CliError> {
        let mut keep = vec![wanted.is_empty(); self.results.len()];
        if !wanted.is_empty() {
            let index = QuantityIndex::new(self.results.iter().map(|r| r.output_name.as_str()));
            let ids = self
                .ids
                .iter()
                .enumerate()
                .map(|(i, id)| (id.to_ascii_lowercase(), i))
                .collect::<std::collections::HashMap<_, _>>();
            for name in wanted {
                let i = if let Some(&i) = ids.get(&name.trim().to_ascii_lowercase()) {
                    i
                } else {
                    match index.matching(name).as_slice() {
                        [i] => *i,
                        [] => return Err(invalid(format!("FFT request '{name}' is missing"))),
                        _ => return Err(invalid(format!("FFT request '{name}' is ambiguous"))),
                    }
                };
                if std::mem::replace(&mut keep[i], true) {
                    return Err(invalid(format!(
                        "FFT request '{}' selected twice",
                        self.ids[i]
                    )));
                }
            }
        }
        Ok(keep)
    }

    pub(crate) fn write_subset(&self, args: &ConvertArgs) -> Result<(), CliError> {
        let keep = self.selection(&args.variables)?;
        for bound in [&args.start, &args.stop].into_iter().flatten() {
            if bound.is_negative()
                || (bound.value() == 0. && bound.grid_position(0) != Some((0, true)))
            {
                return Err(invalid(
                    "FFT frequency bounds must be nonnegative and representable in Hz",
                ));
            }
        }
        let start = args.start.as_ref().map_or(0., NumericBound::value);
        let stop = args
            .stop
            .as_ref()
            .map_or(f64::INFINITY, NumericBound::value);
        let mut results = Vec::new();
        for (i, r) in self.results.iter().enumerate().filter(|(i, _)| keep[*i]) {
            let id = &self.ids[i];
            if !r.status.is_complete() || r.bins.is_empty() {
                return Err(CliError::VerificationFailed {
                    message: format!("{id} has no complete spectrum to select"),
                });
            }
            let first = r.bins.partition_point(|b| b.frequency < start);
            let end = r.bins.partition_point(|b| b.frequency <= stop);
            if first >= end {
                return Err(invalid(format!(
                    "no FFT bins of {id} in the requested Hz interval"
                )));
            }
            let mut original =
                FftRawMetadataResult::new(r, i + 1, id, &self.parent, &self.requests[i]);
            // Whole-spectrum figures cannot be attributed to just these bins.
            original.metrics = None;
            calibration(&args.input, &original)?;
            let unit = fft_value_unit(r.physical_type, r.format)
                .map_err(|err| invalid(err.to_string()))?;
            results.push(Selected {
                original,
                original_bin_count: r.bins.len(),
                first_bin: first,
                last_bin: end - 1,
                spectrum: FftJsonSpectrum {
                    frequency_unit: "Hz",
                    value_unit: unit,
                    phase_unit: "degree",
                    complex_representation: "cartesian",
                    bins: FftJsonBins(&r.bins[first..end]),
                },
            });
        }
        let subset = Subset {
            schema: SCHEMA.into(),
            schema_version: 1,
            analysis: ANALYSIS.into(),
            partial: true,
            parent_analysis_id: self.parent.clone(),
            coordinate: self.coordinate.as_ref().map(|c| FftRawCoordinate {
                coordinate_id: c.id.clone(),
                ordinal: c.ordinal,
                tag: c.tag.clone(),
                assignment: c.assignment.clone(),
            }),
            original_result_count: self.results.len(),
            results,
        };
        let output = &args.output;
        publish::artifact(output, |writer| {
            serde_json::to_writer_pretty(&mut *writer, &subset).map_err(|e| {
                if crate::abort::reason().is_some() {
                    CliError::Interrupted
                } else {
                    CliError::output_json_error(output, e)
                }
            })?;
            writer
                .write_all(b"\n")
                .map_err(|e| CliError::output_error(output, e))
        })
        .map_err(|e| map_atomic_output_error(output, e))
    }

    pub(crate) fn inspect_subset(
        path: &Path,
        content: &str,
        limits: ResourceLimits,
    ) -> Result<Vec<Value>, CliError> {
        admit_json_numbers(path, content, limits)?;
        let subset = Subset::<Spectrum>::decode_numeric_json(content, &crate::abort::ProcessAbort)
            .map_err(|e| match e {
                rspice_core::io::json::JsonDecodeError::Aborted => CliError::Interrupted,
                e => conversion_error(path, e),
            })?;
        if subset.schema != SCHEMA
            || subset.schema_version != 1
            || subset.analysis != ANALYSIS
            || !subset.partial
            || subset.results.is_empty()
            || subset.original_result_count < subset.results.len()
        {
            return Err(conversion_error(path, "invalid partial FFT envelope"));
        }
        let mut previous = 0;
        let mut samples = 0usize;
        let mut sections = Vec::with_capacity(subset.results.len());
        let mut originals = Vec::with_capacity(subset.results.len());
        for selected in subset.results {
            let o = &selected.original;
            if o.ordinal <= previous
                || o.ordinal > subset.original_result_count
                || !selected.valid()
            {
                return Err(conversion_error(
                    path,
                    format!("invalid partial FFT data for '{}'", o.analysis_id),
                ));
            }
            previous = o.ordinal;
            samples = samples.saturating_add(o.sampling.point_count);
            crate::commands::waveform_io::enforce_resource_limit(
                path,
                rspice_core::ResourceKind::ExternalDataValues,
                samples,
                limits.max_external_data_values,
            )?;
            calibration(path, o)?;
            let bins = &selected.spectrum.bins;
            sections.push(json!({
                "name":o.analysis_id,"analysis":"fft","fidelity":"partial_spectrum","partial":true,
                "parent_analysis_id":subset.parent_analysis_id,"coordinate":subset.coordinate,
                "ordinal":o.ordinal,"original_result_count":subset.original_result_count,
                "original_bin_count":selected.original_bin_count,"rows":bins.len(),
                "first_bin":selected.first_bin,"last_bin":selected.last_bin,
                "axis":{"name":"frequency","unit":"Hz","range":[bins[0].frequency_hz,bins[bins.len()-1].frequency_hz]},
                "source":o.source,"signals":[o.signal],"sampling":o.sampling,"transform":o.transform
            }));
            originals.push(selected.original);
        }
        let metadata = metadata_envelope(subset.parent_analysis_id, subset.coordinate, originals);
        validate_fft_metadata(&metadata, true).map_err(|e| conversion_error(path, e))?;
        Ok(sections)
    }
}

impl Selected<Spectrum> {
    fn valid(&self) -> bool {
        let o = &self.original;
        let sampling = &o.sampling;
        let resolution = o.transform.frequency_resolution_hz;
        if !o.status.is_complete()
            || o.metrics.is_some()
            || sampling.point_count < 4
            || !sampling.point_count.is_power_of_two()
            || self.original_bin_count != sampling.point_count / 2 + 1
            || self.first_bin > self.last_bin
            || self.last_bin >= self.original_bin_count
            || self.spectrum.bins.len() != self.last_bin - self.first_bin + 1
            || self.spectrum.frequency_unit != "Hz"
            || self.spectrum.phase_unit != "degree"
            || self.spectrum.complex_representation != "cartesian"
            || self.spectrum.value_unit != o.signal.unit
        {
            return false;
        }
        self.spectrum.bins.iter().enumerate().all(|(i, b)| {
            let expected = b.value.real.hypot(b.value.imaginary);
            let phase = b.value.imaginary.atan2(b.value.real).to_degrees();
            b.index == i + self.first_bin
                && fft_values_close(b.frequency_hz, b.index as f64 * resolution)
                && expected.is_finite()
                && b.magnitude >= 0.
                && fft_values_close(b.magnitude, expected)
                && (expected <= 1e-14 || fft_phase_distance_degrees(b.phase_degrees, phase) <= 1e-9)
                && (o.transform.format != "normalized"
                    || b.magnitude <= 1.
                    || fft_values_close(b.magnitude, 1.))
        })
    }
}
