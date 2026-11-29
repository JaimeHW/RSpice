//! An AC or noise result swept over the temperature or a test variable at one
//! frequency, read against the values it swept.
//!
//! The engine runs such a sweep as a frequency table whose frequency column
//! holds the one frequency on every row, so the result it hands back is laid
//! out against that frequency, the same number at every sample. The values that
//! differ from row to row are the swept column's, and those are what the
//! result's samples are kept against.

use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::waveform::{RetainedWaveform, WaveformValues};
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::config::AcDataParameterColumn;

/// The one frequency and the swept column of `spec`, when it is a table this
/// run authored whose rows all hold one frequency beside a single swept
/// column: the shape an AC or noise swept over a variable runs as.
#[must_use]
pub fn swept_variable_of(spec: &AnalysisSpec) -> Option<(f64, &AcDataParameterColumn)> {
    let (frequencies, columns) = match spec {
        AnalysisSpec::AcData {
            table_options,
            frequencies,
            ..
        } if !table_options.from_netlist => (frequencies, &table_options.parameter_columns),
        AnalysisSpec::Noise {
            explicit_frequencies: Some(frequencies),
            parameter_columns,
            ..
        } => (frequencies, parameter_columns),
        _ => return None,
    };
    let [column] = columns.as_slice() else {
        return None;
    };
    let first = *frequencies.first()?;
    (column.values.len() == frequencies.len()
        && frequencies
            .iter()
            .all(|frequency| frequency.to_bits() == first.to_bits()))
    .then_some((first, column))
}

/// Keep `result`'s samples against the values `spec` swept, and say so in its
/// payload, when `spec` is a sweep over a variable at one frequency.
///
/// A run a model's `$finish` ended early solved a prefix of the rows, so its
/// samples take the same prefix of the values. Samples longer than the table
/// are not this sweep's and are left as they are.
pub fn retain_swept_variable<W: AsMut<RetainedWaveform>>(
    result: &mut AnalysisResult<W>,
    spec: Option<&AnalysisSpec>,
) {
    if !result.success || !matches!(result.analysis_type, AnalysisType::Ac | AnalysisType::Noise) {
        return;
    }
    let Some((frequency_hz, column)) = spec.and_then(swept_variable_of) else {
        return;
    };
    let values = &column.values;
    if result
        .waveforms
        .iter_mut()
        .any(|waveform| waveform.as_mut().y.len() > values.len())
    {
        return;
    }
    let whole = WaveformValues::from(values.clone());
    for waveform in &mut result.waveforms {
        let waveform = waveform.as_mut();
        let samples = waveform.y.len();
        waveform.x = if samples == values.len() {
            whole.clone()
        } else {
            WaveformValues::from(values[..samples].to_vec())
        };
    }
    // A noise density at one frequency has no band to integrate over, so
    // the band's totals and its ranked contributors are not this result's.
    result.noise_summary = None;
    result.result_payload = Some(AnalysisResultPayload::SweptVariable {
        variable: column.name.clone(),
        frequency_hz,
        logarithmic: steps_by_a_factor(values),
    });
}

/// Whether `values` step by one constant factor and not by one constant
/// difference: a sweep per decade or octave.
fn steps_by_a_factor(values: &[f64]) -> bool {
    if values.len() < 3 || values.iter().any(|value| *value <= 0.0) {
        return false;
    }
    let close = |left: f64, right: f64| (left - right).abs() <= 1e-9 * left.abs().max(right.abs());
    let ratio = values[1] / values[0];
    let difference = values[1] - values[0];
    let geometric = values
        .windows(2)
        .all(|pair| close(pair[1] / pair[0], ratio));
    let arithmetic = values
        .windows(2)
        .all(|pair| close(pair[1] - pair[0], difference));
    geometric && !arithmetic
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decade_grid_reads_on_a_log_scale_and_a_linear_one_does_not() {
        assert!(steps_by_a_factor(&[100.0, 1e3, 1e4, 1e5]));
        assert!(!steps_by_a_factor(&[-40.0, -25.0, -10.0, 5.0]));
        assert!(!steps_by_a_factor(&[1.0, 2.0, 3.0]));
        assert!(!steps_by_a_factor(&[1.0, 2.0]));
    }
}
