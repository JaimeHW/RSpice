//! CSV and exact text encoders over already-selected canonical result records.
//!
//! The application owns view/cache admission, filenames and publication.

mod analysis_stack;
mod correlation;
mod network_matrix;
mod noise_report;
mod operating_point_report;
mod optimization;
mod selection;
mod sink;
mod typed;
pub use analysis_stack::{
    AnalysisStackCsvError, AnalysisStackFacts, StackAnalysis, StackDelimiter, check_analysis_stack,
    write_analysis_stack,
};
pub use correlation::{CorrelationCsvError, encode_correlation_csv};
pub use network_matrix::encode_network_matrix_csv;
pub use noise_report::NoiseReportCsv;
pub use operating_point_report::OperatingPointReportCsv;
pub use optimization::{EncodedOptimizationCsv, encode_optimization_csv};
pub use selection::{
    encode_artifact_text, encode_exact_sample, encode_selection_text, encode_signal_tsv,
};
pub use sink::{ResultTableError, write_table_text};
pub use typed::{
    EncodedTypedCsv, TypedCsvSummary, encode_typed_result_csv, write_typed_result_table,
};

use crate::table::escape_csv_field as csv_text;
use rspice_core::analysis::signal_integrity::{BerEstimate, EyeMeasurements};
use rspice_results::fft::data::FftData;
use rspice_results::histogram::{Histogram, HistogramDistribution};

/// Encode the selected spectrum with the source identity supplied by its owner.
pub fn encode_spectrum_csv(source: &str, data: &FftData) -> String {
    let mut contents = String::from("field,value,unit\n");
    for (field, value, unit) in [
        ("source", csv_text(source), ""),
        ("window", csv_text(data.window.display_name()), ""),
        ("fft_size", data.fft_size.to_string(), ""),
        ("sample_rate", format!("{:.17e}", data.sample_rate), "Hz"),
        (
            "resolution_bandwidth",
            format!("{:.17e}", data.resolution_bandwidth()),
            "Hz",
        ),
        (
            "normalization",
            csv_text(data.normalization.display_name()),
            "",
        ),
    ] {
        contents.push_str(&format!("{field},{value},{unit}\n"));
    }
    contents.push_str("\nfrequency_hz,magnitude,magnitude_db,phase_rad\n");
    for point in &data.points {
        contents.push_str(&format!(
            "{:.17e},{:.17e},{:.17e},{:.17e}\n",
            point.frequency,
            point.magnitude,
            point.magnitude_db(),
            point.phase
        ));
    }
    contents
}

/// Encode exact bins and the selected distribution's data-space coordinates.
pub fn encode_histogram_csv(histogram: &Histogram, display: &HistogramDistribution) -> String {
    let mut contents = String::from("field,value,unit\n");
    for (field, value) in [
        ("measurement", csv_text(&histogram.name)),
        ("display_mode", csv_text(display.mode.label())),
        ("ordinate_unit", csv_text(display.mode.unit())),
        ("total_count", histogram.total_count.to_string()),
        ("total_weight", format!("{:.17e}", histogram.total_weight)),
        ("underflow", histogram.underflow.to_string()),
        ("overflow", histogram.overflow.to_string()),
        ("data_min", format!("{:.17e}", histogram.data_min)),
        ("data_max", format!("{:.17e}", histogram.data_max)),
    ] {
        contents.push_str(&format!("{field},{value},\n"));
    }
    contents.push_str("\nbin_lower,bin_upper,count,weight\n");
    for bin in &histogram.bins {
        contents.push_str(&format!(
            "{:.17e},{:.17e},{},{:.17e}\n",
            bin.lower, bin.upper, bin.count, bin.weight
        ));
    }
    if display.cdf.is_some() {
        contents.push_str("\nobservation,cumulative_probability\n");
        for (x, y) in display.source_points(histogram) {
            contents.push_str(&format!("{x:.17e},{y:.17e}\n"));
        }
    } else {
        contents.push_str("\nbin_center,display_ordinate\n");
        for (x, y) in display.source_points(histogram) {
            contents.push_str(&format!("{x:.17e},{y:.17e}\n"));
        }
    }
    contents
}

/// A measurement that could not be made exports as an empty cell, not as a
/// zero: a spreadsheet that averages a column of rise times must not be handed
/// a `0 s` that no acquisition contains.
///
/// An *unbounded* measurement keeps its value and exports as `inf`. The Q and
/// SNR of a noiseless eye are unbounded, which is an answer — the sheet prints
/// `∞` for them — and blanking it here would tell a reader the eye had no Q at
/// all, which is the one thing an empty cell in this column means.
fn csv_measurement(value: Option<f64>) -> String {
    value.map_or_else(String::new, |value| format!("{value:.17e}"))
}

/// Encode measurements and the acquisition/timebase context selected by the
/// caller, of the eye of `signal`, whose levels are in `unit`. `opening_ber` is the error rate the total jitter and the
/// horizontal opening are read at.
///
/// A fraction is named a fraction and every dimensioned figure carries its
/// unit. Random and deterministic jitter are the dual-Dirac fit's, empty
/// when the record has too few crossings to fit; the estimated error rate
/// is empty where the eye has no random noise to estimate one from, and
/// `estimated_ber_basis` says which.
pub fn encode_eye_measurements_csv(
    (signal, unit): (&str, &str),
    acquisitions: usize,
    unit_intervals: u32,
    unit_interval_source: &str,
    m: &EyeMeasurements,
    opening_ber: f64,
) -> String {
    let fit = m.bathtub.fit.as_ref();
    let exact = |value: f64| format!("{value:.17e}");
    let area = format!("{unit}*UI");
    let mut rows: Vec<(String, String, &str)> = vec![
        ("signal".into(), csv_text(signal), ""),
        ("acquisitions".into(), acquisitions.to_string(), ""),
        ("unit_intervals".into(), unit_intervals.to_string(), ""),
        ("data_rate".into(), exact(m.data_rate), "b/s"),
        ("unit_interval".into(), exact(m.unit_interval), "s"),
        (
            "unit_interval_source".into(),
            csv_text(unit_interval_source),
            "",
        ),
        ("eye_height".into(), exact(m.eye_height), unit),
        ("eye_width".into(), exact(m.eye_width), "UI"),
        (
            "eye_area".into(),
            exact(m.eye_area),
            area.trim_start_matches('*'),
        ),
        ("vertical_margin".into(), exact(m.vertical_margin), unit),
        ("horizontal_margin".into(), exact(m.horizontal_margin), "UI"),
        ("amplitude".into(), csv_measurement(m.amplitude), unit),
        ("rise_time".into(), csv_measurement(m.rise_time), "s"),
        ("fall_time".into(), csv_measurement(m.fall_time), "s"),
        ("jitter_pp".into(), exact(m.jitter_pp), "s"),
        ("jitter_rms".into(), exact(m.jitter_rms), "s"),
        (
            "jitter_rj".into(),
            csv_measurement(fit.map(|fit| fit.random_rms())),
            "s",
        ),
        (
            "jitter_dj".into(),
            csv_measurement(fit.map(|fit| fit.deterministic())),
            "s",
        ),
        // A rate the reader states reads as they stated it.
        ("opening_ber".into(), format!("{opening_ber:e}"), ""),
        (
            "jitter_tj".into(),
            csv_measurement(fit.and_then(|fit| fit.total_jitter(opening_ber))),
            "s",
        ),
        (
            "eye_opening_at_ber".into(),
            csv_measurement(fit.and_then(|fit| fit.opening(opening_ber))),
            "UI",
        ),
        (
            "crossing_level".into(),
            csv_measurement(m.crossing_level),
            unit,
        ),
        (
            "crossing_fraction".into(),
            csv_measurement(m.crossing_percentage),
            "",
        ),
        ("snr".into(), csv_measurement(m.snr_db), "dB"),
        ("q_factor".into(), csv_measurement(m.q_factor), ""),
        ("estimated_ber".into(), csv_measurement(m.ber.value()), ""),
        (
            "estimated_ber_basis".into(),
            match m.ber {
                BerEstimate::FromQ(_) => "gaussian tail of q_factor",
                BerEstimate::NoRandomNoise => "none: not Gaussian",
                BerEstimate::Unmeasured => "",
            }
            .to_owned(),
            "",
        ),
    ];
    for (index, level) in m.levels.iter().enumerate() {
        rows.push((format!("level_{index}_mean"), exact(level.mean), unit));
        rows.push((format!("level_{index}_sigma"), exact(level.sigma), unit));
    }
    for (index, opening) in m.openings.iter().enumerate() {
        rows.push((
            format!("opening_{index}_threshold"),
            exact(opening.threshold),
            unit,
        ));
        rows.push((
            format!("opening_{index}_height"),
            exact(opening.height),
            unit,
        ));
        rows.push((format!("opening_{index}_width"), exact(opening.width), "UI"));
        rows.push((
            format!("opening_{index}_q_factor"),
            csv_measurement(opening.q_factor),
            "",
        ));
    }

    let mut contents = String::from("field,value,unit\n");
    for (field, value, unit) in rows {
        contents.push_str(&format!("{field},{value},{unit}\n"));
    }
    contents
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_results::fft::data::SpectrumNormalization;
    use rspice_results::fft::pipeline::MIN_FFT_SAMPLES;
    use rspice_results::fft::window::WindowFunction;
    use rspice_results::histogram::{HistogramBuilder, HistogramDisplayMode};

    #[test]
    fn derived_documents_retain_exact_sections_units_and_unavailable_measurements() {
        let spectrum = FftData::from_time_domain_with_normalization(
            "record",
            &[0.0; MIN_FFT_SAMPLES],
            8_000.0,
            WindowFunction::Rectangular,
            SpectrumNormalization::Peak,
        )
        .unwrap();
        let text = encode_spectrum_csv("V(out,\"ref\")", &spectrum);
        let records = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes())
            .records()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(&records[1][1], "V(out,\"ref\")");
        assert!(
            records
                .iter()
                .any(|row| row.get(0) == Some("sample_rate") && row.get(2) == Some("Hz"))
        );
        assert!(text.contains("\nfrequency_hz,magnitude,magnitude_db,phase_rad\n"));
        assert!(
            text.contains(
                "0.00000000000000000e0,0.00000000000000000e0,-inf,0.00000000000000000e0\n"
            )
        );

        let samples = [1.0, 1.0, 3.0];
        let histogram = HistogramBuilder::new().bin_count(1).build(&samples);
        for mode in [HistogramDisplayMode::Count, HistogramDisplayMode::Cdf] {
            let display = HistogramDistribution::new(&histogram, &samples, mode).unwrap();
            let text = encode_histogram_csv(&histogram, &display);
            assert!(text.contains("\nbin_lower,bin_upper,count,weight\n"));
            if mode == HistogramDisplayMode::Cdf {
                assert!(text.contains("\nobservation,cumulative_probability\n"));
                assert!(text.ends_with("3.00000000000000000e0,1.00000000000000000e0\n"));
            } else {
                assert!(text.contains("\nbin_center,display_ordinate\n"));
            }
        }

        let measurements = EyeMeasurements {
            snr_db: Some(f64::INFINITY),
            q_factor: Some(f64::INFINITY),
            ber: BerEstimate::NoRandomNoise,
            crossing_percentage: Some(0.5),
            fall_time: Some(-0.0),
            ..Default::default()
        };
        let text = encode_eye_measurements_csv(
            ("OUT", "V"),
            3,
            2,
            "auto from 6 edges (low confidence)",
            &measurements,
            1e-12,
        );
        assert!(text.contains("\nsignal,OUT,\nacquisitions,3,\nunit_intervals,2,\n"));
        assert!(text.contains("unit_interval_source,auto from 6 edges (low confidence),\n"));
        assert!(text.contains("rise_time,,s\nfall_time,-0.00000000000000000e0,s\n"));
        // A fraction is named a fraction; the area has its unit.
        assert!(text.contains("\ncrossing_fraction,5.00000000000000000e-1,\n"));
        assert!(text.contains("\neye_area,0.00000000000000000e0,V*UI\n"));
        assert!(!text.contains("crossing_percentage"));
        // Unfitted jitter and an eye with no random noise leave their cells
        // empty and say why.
        assert!(text.contains("\njitter_rj,,s\njitter_dj,,s\nopening_ber,1e-12,\njitter_tj,,s\n"));
        assert!(text.contains(
            "\nsnr,inf,dB\nq_factor,inf,\nestimated_ber,,\nestimated_ber_basis,none: not Gaussian,\n"
        ));
    }
}
