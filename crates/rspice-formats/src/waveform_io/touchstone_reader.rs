//! Fail-closed Touchstone v1/v2 S-parameter import for results.
//!
//! The file is read by `rspice-touchstone`, which every consumer of a
//! Touchstone file shares; results import admits S data only, refuses
//! mixed-mode data, and keeps its 64-port cap, and lays the matrices out as
//! one real and one imaginary signal per entry.

use super::{MAX_TOUCHSTONE_PORTS, SignalType, TouchstoneError, WaveformDataset, WaveformSignal};
use std::path::Path;

/// Parse one selected Touchstone artifact without touching project state.
pub fn read_touchstone_bytes(
    source_name: &str,
    bytes: &[u8],
) -> Result<WaveformDataset, TouchstoneError> {
    read_touchstone_bytes_with_limit(source_name, bytes, usize::MAX)
}

/// Decode a Touchstone document while bounding numeric input and expanded
/// matrix storage before allocation. The limit includes independently sampled
/// noise traces, including their retained coordinate copies, and explicit
/// per-port reference values.
pub fn read_touchstone_bytes_with_limit(
    source_name: &str,
    bytes: &[u8],
    max_values: usize,
) -> Result<WaveformDataset, TouchstoneError> {
    let network = rspice_touchstone::read_with(
        source_name,
        bytes,
        &rspice_touchstone::ReadOptions {
            max_values,
            max_ports: Some(MAX_TOUCHSTONE_PORTS),
            non_s_data: false,
            mixed_mode: false,
        },
    )?;
    let num_ports = network.ports;
    let frequency_count = network.frequencies_hz.len();

    let mut dataset = WaveformDataset::new(
        Path::new(source_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("touchstone"),
    );
    dataset.analysis = "S-Parameter".to_owned();
    dataset
        .metadata
        .insert("format".to_owned(), "touchstone".to_owned());
    dataset.metadata.insert(
        "touchstone_version".to_owned(),
        network.version.major().to_string(),
    );
    dataset
        .metadata
        .insert("num_ports".to_owned(), num_ports.to_string());
    dataset.metadata.insert(
        "z0_ports".to_owned(),
        network
            .reference_ohms
            .iter()
            .map(f64::to_string)
            .collect::<Vec<_>>()
            .join(","),
    );
    let mut x_signal = WaveformSignal::new("frequency", SignalType::Frequency);
    x_signal.data = network.frequencies_hz.clone();
    dataset.set_x(x_signal);
    for row in 1..=num_ports {
        for column in 1..=num_ports {
            let name = if num_ports <= 9 {
                format!("S{row}{column}")
            } else {
                format!("S{row}_{column}")
            };
            let values =
                (0..frequency_count).map(|index| network.entry(index, row - 1, column - 1));
            let mut real = WaveformSignal::new(format!("{name}_RE"), SignalType::SParameter);
            real.data = values.clone().map(|value| value.re).collect();
            dataset.add_signal(real);
            let mut imag = WaveformSignal::new(format!("{name}_IM"), SignalType::SParameter);
            imag.data = values.map(|value| value.im).collect();
            dataset.add_signal(imag);
        }
    }
    let noise_records = network
        .noise
        .iter()
        .map(|record| {
            [
                record.frequency_hz,
                record.fmin_db,
                record.gamma_magnitude,
                record.gamma_angle_degrees,
                record.rn,
            ]
        })
        .collect::<Vec<_>>();
    super::touchstone_noise::append_noise_signals(
        &mut dataset,
        &noise_records,
        network.option_reference_ohms,
        network.reference_ohms[0],
        network.version.major(),
    )?;
    Ok(dataset)
}

#[cfg(test)]
mod tests {
    #[test]
    fn reference_admission_precedes_decoding_and_allocation() {
        for references in ["50 invalid", "50\ninvalid"] {
            let source = format!(
                "[Version] 2.0\n# Hz S RI R 50\n[Number of Ports] 2\n[Reference] {references}\n"
            );
            let error = super::read_touchstone_bytes_with_limit("network.ts", source.as_bytes(), 1)
                .unwrap_err();
            assert!(
                matches!(
                    error,
                    super::TouchstoneError::ValueLimit {
                        requested: 2,
                        limit: 1
                    }
                ),
                "{error}"
            );
        }
        let source =
            "[Version] 2.0\n# Hz S RI R 50\n[Number of Ports] 1\n[Reference] 50 75 invalid\n";
        let error = super::read_touchstone_bytes("network.ts", source.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("[Reference] count"), "{error}");
    }

    #[test]
    fn unsupported_port_counts_are_rejected_before_reference_data() {
        let source = "[Version] 2.0\n# Hz S RI R 50\n[Number of Ports] 65\n[Reference] invalid\n";
        let error = super::read_touchstone_bytes("network.ts", source.as_bytes()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("a Touchstone import takes 1 to 64"),
            "{error}"
        );
    }

    #[test]
    fn numeric_admission_precedes_token_and_expanded_matrix_allocation() {
        for (source, limit, requested) in [
            ("# Hz S RI R 50\n1 0 0 1 0 1 0 0 0\n", 8, 9),
            (
                "[Version] 2.0\n# Hz S RI R 50\n[Number of Ports] 3\n[Number of Frequencies] 1\n[Matrix Format] Lower\n[Network Data]\n1 0 0 1 0 0 0 1 0 1 0 0 0\n[End]\n",
                15,
                19,
            ),
        ] {
            let error =
                super::read_touchstone_bytes_with_limit("fixture.ts", source.as_bytes(), limit)
                    .unwrap_err();
            assert!(
                matches!(error, super::TouchstoneError::ValueLimit { requested: actual, limit: actual_limit } if actual == requested && actual_limit == limit),
                "{error}"
            );
        }
    }

    use super::*;

    /// One matrix entry, as the reader materialized it.
    fn entry(dataset: &WaveformDataset, row: usize, column: usize, index: usize) -> (f64, f64) {
        let name = format!("S{row}{column}");
        let component = |suffix: &str| {
            dataset
                .signals
                .iter()
                .find(|signal| signal.name == format!("{name}_{suffix}"))
                .unwrap_or_else(|| panic!("{name}_{suffix} is missing"))
                .data[index]
        };
        (component("RE"), component("IM"))
    }

    /// Touchstone lays a Full matrix out row-wise for every network of three
    /// ports and above: `<freq> <N11> <N12> <N13>`, then `<N21> <N22> <N23>`,
    /// then `<N31> <N32> <N33>` (Touchstone 2.0 specification, "3-port and
    /// 4-port Networks"). Every entry in this fixture names its own position,
    /// so a column-wise reading returns S21 where S12 was written.
    #[test]
    fn a_three_port_full_matrix_is_read_row_wise() {
        let dataset = read_touchstone_bytes(
            "network.s3p",
            b"!3-port S-parameter data, one matrix row per line\n\
              # Hz S RI R 50\n\
              1.0 0.11 0.01 0.12 0.02 0.13 0.03\n\
              0.21 0.04 0.22 0.05 0.23 0.06\n\
              0.31 0.07 0.32 0.08 0.33 0.09\n",
        )
        .expect("a spec-shaped 3-port file parses");

        assert_eq!(dataset.point_count(), 1);
        for (row, column, real, imag) in [
            (1, 1, 0.11, 0.01),
            (1, 2, 0.12, 0.02),
            (1, 3, 0.13, 0.03),
            (2, 1, 0.21, 0.04),
            (2, 2, 0.22, 0.05),
            (2, 3, 0.23, 0.06),
            (3, 1, 0.31, 0.07),
            (3, 2, 0.32, 0.08),
            (3, 3, 0.33, 0.09),
        ] {
            assert_eq!(
                entry(&dataset, row, column, 0),
                (real, imag),
                "S{row}{column}"
            );
        }
    }

    /// A 4-port file carries four pairs per matrix row, in the same row-wise
    /// order. The reader must not care how the rows are broken into lines.
    #[test]
    fn a_four_port_full_matrix_is_read_row_wise() {
        let dataset = read_touchstone_bytes(
            "network.s4p",
            b"# Hz S RI R 50\n\
              1.0 0.11 0 0.12 0 0.13 0 0.14 0\n\
              0.21 0 0.22 0 0.23 0 0.24 0\n\
              0.31 0 0.32 0 0.33 0 0.34 0\n\
              0.41 0 0.42 0 0.43 0 0.44 0\n",
        )
        .expect("a spec-shaped 4-port file parses");

        for row in 1..=4 {
            for column in 1..=4 {
                let expected = (row as f64 * 10.0 + column as f64) / 100.0;
                assert_eq!(
                    entry(&dataset, row, column, 0).0,
                    expected,
                    "S{row}{column}"
                );
            }
        }
    }

    /// `[Matrix Format] Lower` and `Upper` are still row-wise: Lower gives
    /// row *r* its columns 1..=*r*, Upper gives row *r* its columns *r*..=*n*
    /// (Touchstone 2.0 specification, "3-port and 4-port Networks"). The
    /// absent half is the reciprocal mirror of the half that is present.
    #[test]
    fn triangular_matrix_formats_are_read_row_wise() {
        let lower = read_touchstone_bytes(
            "lower.ts",
            b"[Version] 2.0\n\
              # Hz S RI R 50\n\
              [Number of Ports] 3\n\
              [Number of Frequencies] 1\n\
              [Matrix Format] Lower\n\
              [Network Data]\n\
              1.0 0.11 0.01\n\
              0.21 0.04 0.22 0.05\n\
              0.31 0.07 0.32 0.08 0.33 0.09\n\
              [End]\n",
        )
        .expect("a spec-shaped Lower file parses");
        let upper = read_touchstone_bytes(
            "upper.ts",
            b"[Version] 2.0\n\
              # Hz S RI R 50\n\
              [Number of Ports] 3\n\
              [Number of Frequencies] 1\n\
              [Matrix Format] Upper\n\
              [Network Data]\n\
              1.0 0.11 0.01 0.12 0.02 0.13 0.03\n\
              0.22 0.05 0.23 0.06\n\
              0.33 0.09\n\
              [End]\n",
        )
        .expect("a spec-shaped Upper file parses");

        for (row, column, real, imag) in [
            (1, 1, 0.11, 0.01),
            (2, 1, 0.21, 0.04),
            (2, 2, 0.22, 0.05),
            (3, 1, 0.31, 0.07),
            (3, 2, 0.32, 0.08),
            (3, 3, 0.33, 0.09),
        ] {
            assert_eq!(
                entry(&lower, row, column, 0),
                (real, imag),
                "S{row}{column}"
            );
            // The Lower half is mirrored into the Upper half.
            assert_eq!(
                entry(&lower, column, row, 0),
                (real, imag),
                "S{column}{row}"
            );
        }
        for (row, column, real, imag) in [
            (1, 1, 0.11, 0.01),
            (1, 2, 0.12, 0.02),
            (1, 3, 0.13, 0.03),
            (2, 2, 0.22, 0.05),
            (2, 3, 0.23, 0.06),
            (3, 3, 0.33, 0.09),
        ] {
            assert_eq!(
                entry(&upper, row, column, 0),
                (real, imag),
                "S{row}{column}"
            );
            assert_eq!(
                entry(&upper, column, row, 0),
                (real, imag),
                "S{column}{row}"
            );
        }
    }

    /// Examples 5 and 6 of the Touchstone 2.0 specification describe the same
    /// 4-port network twice: once as a Full matrix, once as a Lower one with
    /// the `[Reference]` arguments split across two lines. Reproduced here
    /// verbatim apart from the `[End]` line the specification's abridged
    /// examples omit, they must import to the same matrix.
    #[test]
    fn the_spec_full_and_lower_examples_describe_one_network() {
        let full = read_touchstone_bytes(
            "example5.ts",
            b"! 4-port S-parameter data\n\
              ! Default impedance is overridden by the [Reference] keyword arguments\n\
              ! Data cannot be represented using 1.0 syntax\n\
              [Version] 2.0\n\
              # GHz S MA R 50\n\
              [Number of Ports] 4\n\
              [Number of Frequencies] 1\n\
              [Reference] 50 75 0.01 0.01\n\
              [Matrix Format] Full\n\
              [Network Data]\n\
              5.00000 0.60 161.24 0.40 -42.20 0.42 -66.58 0.53 -79.34 !row 1\n\
              0.40 -42.20 0.60 161.20 0.53 -79.34 0.42 -66.58 !row 2\n\
              0.42 -66.58 0.53 -79.34 0.60 161.24 0.40 -42.20 !row 3\n\
              0.53 -79.34 0.42 -66.58 0.40 -42.20 0.60 161.24 !row 4\n\
              [End]\n",
        )
        .expect("specification example 5 parses");
        let lower = read_touchstone_bytes(
            "example6.ts",
            b"! 4-port S-parameter data\n\
              ! Note that [Reference] arguments are split across two lines\n\
              [Version] 2.0\n\
              # GHz S MA R 50\n\
              [Number of Ports] 4\n\
              [Number of Frequencies] 1\n\
              [Reference] 50 75\n\
              0.01 0.01\n\
              [Matrix Format] Lower\n\
              [Network Data]\n\
              5.00000 0.60 161.24 !row 1\n\
              0.40 -42.20 0.60 161.20 !row 2\n\
              0.42 -66.58 0.53 -79.34 0.60 161.24 !row 3\n\
              0.53 -79.34 0.42 -66.58 0.40 -42.20 0.60 161.24 !row 4\n\
              [End]\n",
        )
        .expect("specification example 6 parses");

        assert_eq!(full.metadata["z0_ports"], lower.metadata["z0_ports"]);
        assert_eq!(lower.metadata["z0_ports"], "50,75,0.01,0.01");
        for row in 1..=4 {
            for column in 1..=4 {
                let (full_re, full_im) = entry(&full, row, column, 0);
                let (lower_re, lower_im) = entry(&lower, row, column, 0);
                assert!(
                    (full_re - lower_re).abs() < 1e-12 && (full_im - lower_im).abs() < 1e-12,
                    "S{row}{column}: Full ({full_re}, {full_im}) vs Lower ({lower_re}, {lower_im})"
                );
            }
        }
        // Spot-check one off-diagonal entry against the specification text:
        // row 1 column 4 is 0.53 at -79.34 degrees.
        let (real, imag) = entry(&full, 1, 4, 0);
        let expected_angle: f64 = -79.34_f64.to_radians();
        assert!((real - 0.53 * expected_angle.cos()).abs() < 1e-12, "{real}");
        assert!((imag - 0.53 * expected_angle.sin()).abs() < 1e-12, "{imag}");
    }

    /// `[Reference]` arguments may begin on the line after the keyword
    /// (Touchstone 2.0 specification, "[Reference]", and its Example 4).
    #[test]
    fn reference_arguments_may_start_on_the_following_line() {
        let dataset = read_touchstone_bytes(
            "example4.ts",
            b"! Note that the [Reference] keyword arguments appear on a separate line\n\
              [Version] 2.0\n\
              # GHz S MA R 50\n\
              [Number of Ports] 4\n\
              [Reference]\n\
              50 75 0.01 0.01\n\
              [Number of Frequencies] 1\n\
              [Network Data]\n\
              5.00000 0.60 161.24 0.40 -42.20 0.42 -66.58 0.53 -79.34\n\
              0.40 -42.20 0.60 161.20 0.53 -79.34 0.42 -66.58\n\
              0.42 -66.58 0.53 -79.34 0.60 161.24 0.40 -42.20\n\
              0.53 -79.34 0.42 -66.58 0.40 -42.20 0.60 161.24\n\
              [End]\n",
        )
        .expect("specification example 4 parses");

        assert_eq!(dataset.metadata["z0_ports"], "50,75,0.01,0.01");
        assert_eq!(dataset.point_count(), 1);
    }

    /// The keyword is permitted only when the file declares two ports
    /// (Touchstone 2.0 specification, "[Two-Port Data Order]"). Accepting it
    /// elsewhere would let a file assert an ordering the reader then ignores.
    #[test]
    fn two_port_data_order_is_refused_outside_two_port_files() {
        let error = read_touchstone_bytes(
            "three.ts",
            b"[Version] 2.0\n\
              # Hz S RI R 50\n\
              [Number of Ports] 3\n\
              [Two-Port Data Order] 21_12\n\
              [Number of Frequencies] 1\n\
              [Network Data]\n\
              1.0 0.11 0 0.12 0 0.13 0\n\
              0.21 0 0.22 0 0.23 0\n\
              0.31 0 0.32 0 0.33 0\n\
              [End]\n",
        )
        .expect_err("[Two-Port Data Order] is not permitted on a 3-port file");

        assert!(error.to_string().contains("Two-Port Data Order"), "{error}");
    }

    /// A passive reciprocal 3-port measures the same power from port *i* to
    /// port *j* as from *j* to *i*, so the imported matrix must be symmetric.
    /// A transposing reader keeps that property, which is exactly why this
    /// guard is paired with the position-naming fixtures above rather than
    /// standing in for them.
    #[test]
    fn a_reciprocal_three_port_imports_symmetrically() {
        let dataset = read_touchstone_bytes(
            "divider.s3p",
            b"!Passive reciprocal 3-port divider\n\
              # GHz S RI R 50\n\
              1.0 0.10 0.00 0.55 -0.05 0.45 -0.04\n\
              0.55 -0.05 0.20 0.00 0.35 -0.03\n\
              0.45 -0.04 0.35 -0.03 0.30 0.00\n",
        )
        .expect("a reciprocal 3-port file parses");

        for row in 1..=3 {
            for column in 1..=3 {
                let forward = entry(&dataset, row, column, 0);
                let reverse = entry(&dataset, column, row, 0);
                assert!(
                    (forward.0 - reverse.0).abs() < 1e-12 && (forward.1 - reverse.1).abs() < 1e-12,
                    "S{row}{column} {forward:?} != S{column}{row} {reverse:?}"
                );
                // Passive: no entry delivers more than the incident wave.
                assert!(forward.0.hypot(forward.1) <= 1.0, "S{row}{column}");
            }
        }
        assert_eq!(entry(&dataset, 1, 2, 0), (0.55, -0.05));
        assert_eq!(entry(&dataset, 1, 3, 0), (0.45, -0.04));
        assert_eq!(entry(&dataset, 2, 3, 0), (0.35, -0.03));
    }

    #[test]
    fn reads_v2_per_port_references_and_alternate_two_port_order() {
        let dataset = read_touchstone_bytes(
            "network.ts",
            b"[Version] 2.0\n[Number of Ports] 2\n[Number of Frequencies] 2\n[Two-Port Data Order] 12_21\n# MHz S RI R 50\n[Reference] 50 75\n[Network Data]\n1 0.1 0 0.2 0 0.3 0 0.4 0\n2 0.5 0 0.6 0 0.7 0 0.8 0\n[End]\n",
        )
        .expect("valid Touchstone v2");
        assert_eq!(dataset.point_count(), 2);
        assert_eq!(dataset.metadata["z0_ports"], "50,75");
        assert_eq!(
            dataset
                .signals
                .iter()
                .find(|signal| signal.name == "S12_RE")
                .unwrap()
                .data,
            [0.2, 0.6]
        );
        assert_eq!(
            dataset
                .signals
                .iter()
                .find(|signal| signal.name == "S21_RE")
                .unwrap()
                .data,
            [0.3, 0.7]
        );
    }

    #[test]
    fn rejects_unsupported_blocks_nonfinite_values_and_data_after_end() {
        for (name, source, expected) in [
            (
                "mixed.ts",
                "[Version] 2.0\n[Number of Ports] 2\n[Mixed-Mode Order] D1,2\n[End]\n",
                "mixed-mode",
            ),
            ("bad.s1p", "# Hz S RI R 50\n1 NaN 0\n", "finite"),
            (
                "after.ts",
                "[Version] 2.0\n[Number of Ports] 1\n[Network Data]\n1 0 0\n[End]\n2 0 0\n",
                "after [End]",
            ),
        ] {
            let error = read_touchstone_bytes(name, source.as_bytes()).expect_err("must reject");
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn decoding_failures_retain_parser_causes_and_diagnostics() {
        use std::error::Error as _;
        let error = read_touchstone_bytes("bad.s1p", &[0xff]).unwrap_err();
        let TouchstoneError::Encoding(source) = &error else {
            panic!("{error}")
        };
        assert!(error.source().unwrap().is::<std::str::Utf8Error>());
        assert_eq!(
            error.to_string(),
            format!("Touchstone source is not valid UTF-8: {source}")
        );

        for (bytes, expected) in [
            (
                "[Version] bad",
                "Touchstone line 1: invalid [Version] 'bad'",
            ),
            (
                "# Hz S RI R bad",
                "Touchstone line 1: invalid reference impedance 'bad'",
            ),
            (
                "# Hz S RI R 50\n1 bad 0",
                "Touchstone line 2: expected a finite numeric token, got 'bad'",
            ),
            (
                "[Number of Ports] 1\n[Reference] bad",
                "Touchstone line 2: invalid numeric value 'bad'",
            ),
        ] {
            let error = read_touchstone_bytes("bad.s1p", bytes.as_bytes()).unwrap_err();
            assert!(matches!(error, TouchstoneError::InvalidFloat { .. }));
            assert!(error.source().unwrap().is::<std::num::ParseFloatError>());
            assert_eq!(error.to_string(), expected);
        }
        let error = read_touchstone_bytes("bad.s1p", b"[Number of Ports] bad").unwrap_err();
        assert!(matches!(error, TouchstoneError::InvalidInteger { .. }));
        assert!(error.source().unwrap().is::<std::num::ParseIntError>());
        assert_eq!(
            error.to_string(),
            "Touchstone line 1: invalid [Number of Ports] 'bad'"
        );

        let error = read_touchstone_bytes("bad.s1p", b"# Hz S RI R 50\n1 NaN 0").unwrap_err();
        assert!(matches!(error, TouchstoneError::InvalidData(_)));
        assert!(error.source().is_none());
        assert_eq!(
            error.to_string(),
            "Touchstone line 2: expected a finite numeric token, got 'NaN'"
        );
    }
}
