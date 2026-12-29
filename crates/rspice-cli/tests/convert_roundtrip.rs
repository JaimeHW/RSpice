//! Integration tests for `rspice convert`: every supported input format must
//! be readable, conversions must preserve values, and `--variables` /
//! `--start` / `--stop` must subset the data.

mod common;

use common::{quiet_ok as rspice, test_dir};

use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn nullable_real_samples_round_trip_through_all_table_formats() {
    let dir = test_dir("nullable_columns");
    let source = dir.join("source.json");
    let original = serde_json::json!({
        "analysis": "stb", "plot_name": "Nullable loop gain",
        "scale": {"name": "frequency", "type": "frequency", "unit": "Hz", "values": [1.0, 10.0, 100.0]},
        "signals": [
            {"name": "loop", "type": "gain", "unit": "1", "real": [1.0,0.0,2.0], "imag": [0.0,0.0,0.0]},
            {"name": "phase", "type": "phase", "unit": "deg", "values": [0.0,null,0.0]},
            {"name": "absent", "type": "gain", "unit": "dB", "values": [null,null,null]},
            {"name": "Valid(phase)", "type": "voltage", "unit": "V", "values": [7.0,8.0,9.0]}
        ]
    });
    std::fs::write(&source, serde_json::to_vec(&original).unwrap()).unwrap();
    for format in ["raw", "ascii", "hdf5", "csv", "tsv", "json"] {
        let encoded = dir.join(format!("encoded.{format}"));
        let decoded = dir.join(format!("decoded.{format}.json"));
        convert(&source, &encoded, format, &[]);
        convert(&encoded, &decoded, "json", &[]);
        let recovered = common::read_json(&decoded);
        assert_eq!(recovered["scale"]["values"], original["scale"]["values"]);
        assert_eq!(
            recovered["signals"].as_array().unwrap().len(),
            4,
            "{format}"
        );
        for (actual, expected) in recovered["signals"]
            .as_array()
            .unwrap()
            .iter()
            .zip(original["signals"].as_array().unwrap())
        {
            for field in ["name", "values", "real", "imag"] {
                assert_eq!(actual[field], expected[field], "{format}: {field}");
            }
            if !matches!(format, "csv" | "tsv") {
                assert_eq!(actual["unit"], expected["unit"], "{format}");
            }
        }
    }
}

const TRAN_DECK: &str = "* transient convert test
v1 in 0 sin(0 1 1k)
r1 in out 1k
c1 out 0 1u
.tran 10u 200u
.end
";

const AC_DECK: &str = "* ac convert test
v1 in 0 dc 0 ac 1
r1 in out 1k
c1 out 0 1n
.ac dec 2 100k 1meg
.end
";

#[test]
fn empty_coordinate_labels_do_not_discard_the_first_delimited_sample() {
    let dir = test_dir("empty_delimited_coordinate_label");
    let source = dir.join("source.json");
    for values in [vec![1.0], vec![0.0, 1.0, 2.0]] {
        let expected = serde_json::json!({
            "analysis": "converted", "plot_name": "Converted Data",
            "scale": {"name": "", "type": "value", "values": values},
            "signals": [],
        });
        for format in ["csv", "tsv"] {
            std::fs::write(&source, serde_json::to_vec(&expected).unwrap()).unwrap();
            let encoded = dir.join(format!("table.{format}"));
            // Repeat the cycle: neither the header nor a coordinate may drift.
            for _ in 0..2 {
                convert(&source, &encoded, format, &[]);
                assert!(
                    std::fs::read_to_string(&encoded)
                        .unwrap()
                        .starts_with("\"\"\n")
                );
                convert(&encoded, &source, "json", &[]);
                assert_eq!(common::read_json(&source), expected, "{format}");
            }
        }
    }
}

#[test]
fn raw_tables_preserve_exact_labels_without_declaration_collisions() {
    let dir = test_dir("raw_exact_labels");
    let source = dir.join("source.json");
    let mut signals: Vec<_> = ["a b", "ab", "a%20b", "a\tb", "  ", "", "V(α\u{a0}b)"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            serde_json::json!({
                "name": name, "type": "custom\ntype", "unit": "mV",
                "values": [index as f64, index as f64 + 0.5],
            })
        })
        .collect();
    signals.push(
        serde_json::json!({"name": " complex ", "type": "", "real": [1.0,2.0], "imag": [3.0,4.0]}),
    );
    let original = serde_json::json!({
        "analysis": "mixed", "plot_name": " plot\r\nVariables:\nname ",
        "scale": {"name": " time\r\naxis ", "type": "elapsed\ttime", "unit": "ms", "values": [0.0,1.0]},
        "signals": signals,
    });
    std::fs::write(&source, serde_json::to_vec(&original).unwrap()).unwrap();
    for format in ["raw", "ascii"] {
        let encoded = dir.join(format!("labels.{format}"));
        let decoded = dir.join(format!("labels.{format}.json"));
        convert(&source, &encoded, format, &[]);
        convert(&encoded, &decoded, "json", &[]);
        let recovered = common::read_json(&decoded);
        for field in ["plot_name", "scale", "signals"] {
            assert_eq!(recovered[field], original[field], "{format}: {field}");
        }

        // A reader that ignores RSpice metadata must still see separate columns.
        let bytes = std::fs::read(&encoded).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.lines().any(|line| line.starts_with("Command:")));
        assert!(
            text.lines()
                .any(|line| line.starts_with("Option: rspice_table_v4_"))
        );
        let declarations: Vec<_> = text
            .lines()
            .skip_while(|line| *line != "Variables:")
            .skip(1)
            .take_while(|line| *line != "Binary:" && *line != "Values:")
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .collect();
        assert_eq!(declarations.len(), 9);
        assert!(declarations.iter().all(|parts| parts.len() == 3));
        let names: std::collections::HashSet<_> =
            declarations.iter().map(|parts| parts[1]).collect();
        assert_eq!(names.len(), declarations.len());
        assert!(names.contains("a%20b"));
        assert!(names.contains("ab"));
        assert!(names.contains("a%2520b"));
    }
}

#[test]
fn mixed_real_and_complex_raw_columns_keep_their_original_representation() {
    let dir = test_dir("mixed_raw_types");
    let source = dir.join("source.json");
    let original = serde_json::json!({
        "analysis":"mixed", "plot_name":"Mixed typed columns",
        "scale":{"name":"index", "type":"index", "values":[0.0,1.0]},
        "signals":[
            {"name":"frequency", "type":"frequency", "values":[1000.0,2000.0]},
            {"name":"mode_index", "type":"index", "values":[-1.0,0.0]},
            {"name":"V(out)", "type":"voltage", "real":[1.0,2.0], "imag":[0.0,0.0]}
        ]
    });
    std::fs::write(&source, serde_json::to_vec(&original).unwrap()).unwrap();
    for format in ["raw", "ascii"] {
        let encoded = dir.join(format!("mixed.{format}"));
        let decoded = dir.join(format!("decoded.{format}.json"));
        rspice(&[
            "convert",
            source.to_str().unwrap(),
            encoded.to_str().unwrap(),
            "--to",
            format,
        ]);
        rspice(&[
            "convert",
            encoded.to_str().unwrap(),
            decoded.to_str().unwrap(),
            "--to",
            "json",
        ]);
        let recovered = common::read_json(&decoded);
        assert_eq!(recovered["signals"], original["signals"]);
        assert_eq!(recovered["scale"], original["scale"]);
    }
}

#[test]
fn raw_table_titles_do_not_change_layout_or_select_special_decoders() {
    let dir = test_dir("raw_display_titles");
    let source = dir.join("source.json");
    for title in [
        "DC Operating Point",
        " operating point ",
        "DC OP",
        "Transient FFT",
        "Digital Events (rspice-digital-events/1)",
        "Real Events (rspice-real-events/1)",
        "Digital Bus (rspice-digital-bus/1)",
        "",
    ] {
        let original = serde_json::json!({
            "analysis": "table", "plot_name": title,
            "scale": {"name": "time", "type": "time", "unit": "ms", "values": [0.25,0.5,0.75]},
            "signals": [
                {"name": "D(clk)", "type": "digital", "values": [0.0,1.0,0.0]},
                {"name": "E(ctrl)", "type": "real", "values": [2.5,3.5,4.5]},
            ],
        });
        std::fs::write(&source, serde_json::to_vec(&original).unwrap()).unwrap();
        let reference_vcd = dir.join("source.vcd");
        convert(&source, &reference_vcd, "vcd", &[]);
        for format in ["raw", "ascii"] {
            let encoded = dir.join(format!("table.{format}"));
            let decoded = dir.join(format!("table.{format}.json"));
            let converted_vcd = dir.join(format!("table.{format}.vcd"));
            convert(&source, &encoded, format, &[]);
            convert(&encoded, &decoded, "json", &[]);
            let recovered = common::read_json(&decoded);
            for field in ["plot_name", "scale", "signals"] {
                assert_eq!(
                    recovered[field], original[field],
                    "{title:?} {format}: {field}"
                );
            }
            rspice(&[
                "compare",
                source.to_str().unwrap(),
                encoded.to_str().unwrap(),
            ]);
            convert(&encoded, &converted_vcd, "vcd", &[]);
            assert_eq!(
                std::fs::read(&converted_vcd).unwrap(),
                std::fs::read(&reference_vcd).unwrap(),
                "{title:?} {format}"
            );
        }
    }
}

#[test]
fn operating_point_conversion_cycles_keep_the_coordinate_out_of_signals() {
    let dir = test_dir("op_raw_conversion_cycles");
    for input_format in ["csv", "json", "hdf5", "raw", "ascii"] {
        let source = simulate(
            &dir,
            "* op conversion\nV1 in 0 5\nR1 in 0 1k\n.op\n.end\n",
            input_format,
            &format!("op.{input_format}"),
        );
        let reference = dir.join("reference.json");
        convert(&source, &reference, "json", &[]);
        let original = common::read_json(&reference);
        for raw_format in ["raw", "ascii"] {
            let encoded = dir.join(format!("converted.{raw_format}"));
            let decoded = dir.join(format!("converted.{raw_format}.json"));
            convert(&reference, &encoded, raw_format, &[]);
            // Two cycles catch coordinate columns accumulating as signal columns.
            for _ in 0..2 {
                convert(&encoded, &decoded, "json", &[]);
                let recovered = common::read_json(&decoded);
                assert_eq!(
                    recovered["scale"], original["scale"],
                    "{input_format} {raw_format}"
                );
                assert_eq!(
                    recovered["signals"], original["signals"],
                    "{input_format} {raw_format}"
                );
                convert(&decoded, &encoded, raw_format, &[]);
            }
        }
    }
}

/// A digital bridge and a real event node, so a conversion has both kinds of
/// event timeline to carry.
const XSPICE_EVENT_DECK: &str = "* xspice event convert test
v1 in 0 pulse(0 5 0 1n 1n 5n 10n)
abridge1 [in] [d] adc
adac [d] [out] dac
aobs out rnode obs
rout out 0 1k
.model adc adc_bridge(in_low=1 in_high=4)
.model dac dac_bridge(out_low=0 out_high=5 out_undef=2.5)
.model obs v_to_real(gain=2)
.tran 1n 20n
.end
";

/// A mixed Verilog-AMS module with a two-bit discrete output.
///
/// This is the one shape in the tree that makes a *run* declare a bus: the
/// boundary binds one deck node per bit and publishes the range its author
/// wrote, which nothing else on the command line's inputs can say.
const VECTOR_PORT_MODEL: &str = r#"
`include "disciplines.vams"
module vector_mixed(p, n, count);
    inout p, n;
    electrical p, n;
    output [1:0] count;
    reg [1:0] count;
    initial count = 2'b00;
    always #5 count = count + 2'b01;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

/// The deck that instantiates it, with the model written beside it.
///
/// A vector boundary port is one deck node per bit, declared MSB first. The
/// nodes `COUNT#1` and `COUNT#0` are bits 1 and 0 of one net, so the bus they
/// carry is that net, `COUNT [1:0]` (spelled, like the nets, in the deck's
/// upper case), not the port `X1.COUNT` that declared it. Fifteen nanoseconds
/// is four counter states: `00 01 10 11`, one every `#5`.
fn bus_deck(dir: &Path) -> String {
    let model = dir.join("vector_mixed.va");
    std::fs::write(&model, VECTOR_PORT_MODEL).expect("write the model");
    format!(
        "* a two-bit discrete boundary, one deck node per bit\n\
         x1 p 0 count#1 count#0 vector_mixed\n\
         rp p 0 1meg\n\
         .va \"{}\" vector_mixed\n\
         .tran 1n 15n\n\
         .end\n",
        model.display().to_string().replace('\\', "/")
    )
}

fn simulate(dir: &Path, deck: &str, format: &str, out_name: &str) -> PathBuf {
    let deck_path = dir.join("deck.sp");
    std::fs::write(&deck_path, deck).expect("write deck");
    let out = dir.join(out_name);
    rspice(&[
        "run",
        deck_path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "-f",
        format,
    ]);
    out
}

fn convert(input: &Path, output: &Path, to: &str, extra: &[&str]) {
    let mut args = vec![
        "convert",
        input.to_str().unwrap(),
        output.to_str().unwrap(),
        "--to",
        to,
    ];
    args.extend_from_slice(extra);
    rspice(&args);
}

/// A rawfile states each variable's quantity, not its unit. A conversion writes the SI unit each
/// quantity is, as an import of the same file shows it, into every format that carries units.
#[test]
fn a_rawfile_converts_with_the_units_its_quantities_imply() {
    let dir = test_dir("raw_quantity_units");
    for (name, raw, scale, signals) in [
        (
            "tran",
            "Title: rc\nDate: now\nPlotname: Transient Analysis\nFlags: real\nNo. Variables: 3\nNo. Points: 2\nVariables:\n\t0\ttime\ttime\n\t1\tv(out)\tvoltage\n\t2\ti(v1)\tcurrent\nValues:\n0\t0\n\t1\n\t-1e-3\n1\t1e-9\n\t0.5\n\t-5e-4\n",
            "s",
            vec!["V", "A"],
        ),
        (
            "ac",
            "Title: rc\nDate: now\nPlotname: AC Analysis\nFlags: complex\nNo. Variables: 2\nNo. Points: 2\nVariables:\n\t0\tfrequency\tfrequency\n\t1\tv(out)\tvoltage\nValues:\n0\t1,0\n\t1,0\n1\t10,0\n\t0.5,-0.5\n",
            "Hz",
            vec!["V"],
        ),
    ] {
        let source = dir.join(format!("{name}.raw"));
        std::fs::write(&source, raw).unwrap();
        for format in ["json", "hdf5", "csv"] {
            let encoded = dir.join(format!("{name}.{format}"));
            convert(&source, &encoded, format, &[]);
            let json = if format == "json" {
                encoded
            } else {
                let decoded = dir.join(format!("{name}.{format}.json"));
                convert(&encoded, &decoded, "json", &[]);
                decoded
            };
            let read = common::read_json(&json);
            assert_eq!(read["scale"]["unit"], scale, "{name} {format}");
            let units: Vec<_> = read["signals"]
                .as_array()
                .unwrap()
                .iter()
                .map(|signal| signal["unit"].as_str().unwrap_or("none").to_owned())
                .collect();
            assert_eq!(units, signals, "{name} {format}");
        }
    }
}

#[test]
fn typed_table_coordinates_and_quantities_survive_json_hdf5_and_raw() {
    let dir = test_dir("typed_table_cycle");
    let input = dir.join("source.json");
    let hdf5 = dir.join("table.h5");
    let raw = dir.join("table.raw");
    let output = dir.join("result.json");
    let source = serde_json::json!({
        "analysis": "pz", "plot_name": "Pole-Zero Analysis",
        "scale": {"name": "point", "type": "index", "values": [0.0]},
        "signals": [{"name": "pole(1)", "type": "frequency", "real": [-1000.0], "imag": [12.0]}]
    });
    std::fs::write(&input, source.to_string()).unwrap();
    convert(&input, &hdf5, "hdf5", &[]);
    convert(&hdf5, &raw, "ascii", &[]);
    convert(&raw, &output, "json", &[]);
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(result["scale"], source["scale"]);
    assert_eq!(result["signals"], source["signals"]);
    assert_eq!(result["plot_name"], source["plot_name"]);
}

/// One 1k resistor driven by a current source: its output noise density is
/// flat, so the band total is the density times the root of the bandwidth
/// and the input-referred total is that over the 1k transimpedance.
const NOISE_DECK: &str = "* resistor noise with a current-source input
iin 0 out dc 0 ac 1
r1 out 0 1k
.noise v(out) iin dec 1 10 1k
.end
";

#[test]
fn a_spot_noise_spectrum_has_no_integrated_raw_plot() {
    let dir = test_dir("noise_spot");
    let deck = NOISE_DECK.replace("dec 1 10 1k", "lin 1 1k 1k");
    for format in ["raw", "ascii"] {
        let raw = simulate(&dir, &deck, format, &format!("spot.{format}.raw"));
        let file = rspice_core::io::ltspice_raw::parse_raw_plots_bytes_with_limits(
            &std::fs::read(raw).unwrap(),
            Default::default(),
        )
        .unwrap();
        assert_eq!(file.plots.len(), 1);
        assert_eq!(
            file.plots[0].header.plotname,
            "Noise Spectral Density Curves"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// ngspice writes a noise spectrum followed by a one-point "Integrated Noise"
/// plot of its band totals. Without `--section` a conversion reads the
/// spectrum; the totals are their own section.
#[test]
fn noise_rawfiles_carry_their_totals_and_convert_their_spectrum() {
    let dir = test_dir("noise_totals");
    for format in ["raw", "ascii"] {
        let raw = simulate(&dir, NOISE_DECK, format, &format!("noise.{format}.raw"));
        let file = rspice_core::io::ltspice_raw::parse_raw_plots_bytes_with_limits(
            &std::fs::read(&raw).unwrap(),
            Default::default(),
        )
        .unwrap();
        let plots = file
            .plots
            .iter()
            .map(|plot| plot.header.plotname.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            plots,
            ["Noise Spectral Density Curves", "Integrated Noise"],
            "{format}"
        );
        let totals = &file.plots[1];
        let variables = totals
            .variables
            .iter()
            .map(|variable| (variable.name.as_str(), variable.var_type.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            variables,
            [
                ("v(onoise_total)", "voltage"),
                ("i(inoise_total)", "current")
            ]
        );
        let density = file.plots[0].waveforms[1].y[0];
        let output_total = totals.waveforms[0].y[0];
        let input_total = totals.waveforms[1].y[0];
        assert_eq!(totals.waveforms[0].y.len(), 1);
        assert!((output_total / (density * 990f64.sqrt()) - 1.0).abs() < 1e-9);
        assert!((input_total * 1e3 / output_total - 1.0).abs() < 1e-9);
        // ngspice-46 batch rawfile of this deck.
        assert!((output_total / 1.281_027_145_294_307e-7 - 1.0).abs() < 1e-6);

        let spectrum = dir.join(format!("spectrum.{format}.csv"));
        convert(&raw, &spectrum, "csv", &[]);
        let (header, rows) = read_csv(&spectrum);
        assert_eq!(header, ["frequency", "onoise_spectrum", "inoise_spectrum"]);
        assert_eq!(rows.len(), 3);

        let summary = dir.join(format!("totals.{format}.csv"));
        convert(&raw, &summary, "csv", &["--section", "Integrated Noise"]);
        let (header, rows) = read_csv(&summary);
        assert_eq!(header[1..], ["v(onoise_total)", "i(inoise_total)"]);
        assert_eq!(rows, [vec![0.0, output_total, input_total]]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the gain varies the input-referred total divides each step's output
/// by the gain at the step's upper frequency, as ngspice does. ngspice-46
/// gives these totals for an RC low-pass from 1 Hz to 100 kHz.
#[test]
fn noise_rawfile_totals_follow_spice_where_the_gain_varies() {
    let dir = test_dir("noise_totals_rc");
    let deck = "* rc noise
v1 in 0 dc 0 ac 1
r1 in out 1k
c1 out 0 1u
r2 out 0 10k
\r
                .noise v(out) v1 dec 5 1 100k
.end
";
    let raw = simulate(&dir, deck, "raw", "rc.raw");
    let file = rspice_core::io::ltspice_raw::parse_raw_plots_bytes_with_limits(
        &std::fs::read(&raw).unwrap(),
        Default::default(),
    )
    .unwrap();
    let totals = &file.plots[1];
    assert_eq!(totals.variables[1].name, "v(inoise_total)");
    for (waveform, expected) in totals.waveforms.iter().zip([6.393845e-08, 1.698928e-06]) {
        assert!(
            (waveform.y[0] / expected - 1.0).abs() < 2e-6,
            "{}",
            waveform.y[0]
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Parse a CSV file into (header, rows).
fn read_csv(path: &Path) -> (Vec<String>, Vec<Vec<f64>>) {
    let (headers, rows) = common::read_numeric_csv(path);
    (
        headers,
        rows.into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| value.expect("present numeric sample"))
                    .collect()
            })
            .collect(),
    )
}

#[test]
fn binary_raw_to_csv_preserves_values() {
    let dir = test_dir("raw_to_csv");
    let raw = simulate(&dir, TRAN_DECK, "raw", "tran.raw");

    let csv = dir.join("tran.csv");
    convert(&raw, &csv, "csv", &[]);

    let (header, rows) = read_csv(&csv);
    assert_eq!(header[0], "time");
    assert!(
        header.iter().any(|h| h.eq_ignore_ascii_case("V(OUT)")),
        "V(OUT) column missing: {header:?}"
    );
    assert!(rows.len() > 10, "too few data rows: {}", rows.len());

    // Time axis must be increasing and end near 200us
    let last = rows.last().unwrap()[0];
    assert!(
        (last - 200e-6).abs() < 20e-6,
        "unexpected final time {last}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn full_format_cycle_preserves_values() {
    let dir = test_dir("cycle");
    let raw = simulate(&dir, TRAN_DECK, "raw", "tran.raw");

    // raw -> json -> hdf5 -> csv, then compare against direct raw -> csv
    let json = dir.join("tran.json");
    let h5 = dir.join("tran.h5");
    let cycled = dir.join("cycled.csv");
    let direct = dir.join("direct.csv");
    convert(&raw, &json, "json", &[]);
    convert(&json, &h5, "hdf5", &[]);
    convert(&h5, &cycled, "csv", &[]);
    convert(&raw, &direct, "csv", &[]);

    let (header_a, rows_a) = read_csv(&direct);
    let (header_b, rows_b) = read_csv(&cycled);
    assert_eq!(header_a, header_b, "headers diverged through the cycle");
    assert_eq!(rows_a.len(), rows_b.len(), "row count diverged");
    for (ra, rb) in rows_a.iter().zip(&rows_b) {
        for (a, b) in ra.iter().zip(rb) {
            assert!(
                (a - b).abs() <= 1e-12 * a.abs().max(1.0),
                "value diverged through cycle: {a} vs {b}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn complex_ac_survives_csv_and_raw_round_trip() {
    let dir = test_dir("ac_complex");
    let csv = simulate(&dir, AC_DECK, "csv", "ac.csv");

    let (header, _) = read_csv(&csv);
    assert!(
        header.iter().any(|h| h.starts_with("Re(")) && header.iter().any(|h| h.starts_with("Im(")),
        "AC csv must carry Re/Im columns: {header:?}"
    );

    // csv -> raw (complex) -> csv must keep the Re/Im pairing
    let raw = dir.join("ac.raw");
    let back = dir.join("ac_back.csv");
    convert(&csv, &raw, "raw", &[]);
    let raw_text = std::fs::read(&raw).expect("read raw");
    let head = String::from_utf8_lossy(&raw_text[..raw_text.len().min(400)]).to_string();
    assert!(
        head.contains("Flags: complex"),
        "complex flag lost in rawfile header: {head}"
    );

    convert(&raw, &back, "csv", &[]);
    let (header_back, rows) = read_csv(&back);
    assert_eq!(header, header_back, "Re/Im columns diverged");
    assert!(!rows.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn csv_reader_accepts_quoted_comma_signal_names() {
    let dir = test_dir("quoted_signal_name");
    let input = dir.join("diff.csv");
    let output = dir.join("diff.json");
    std::fs::write(&input, "time,\"V(in,out)\"\n0,2.5\n1e-9,2.5\n").expect("write quoted csv");

    convert(&input, &output, "json", &[]);

    let json = std::fs::read_to_string(&output).expect("json output");
    assert!(
        json.contains("\"name\": \"V(in,out)\""),
        "quoted comma-bearing signal name should survive conversion: {json}"
    );
    assert!(
        json.contains("2.5"),
        "signal values should survive conversion: {json}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn utf8_signatures_preserve_waveform_and_operating_point_imports() {
    let dir = test_dir("delimited_utf8_signatures");
    let reference = dir.join("reference.json");
    let recovered = dir.join("recovered.json");
    for (format, separator) in [("csv", ','), ("tsv", '\t')] {
        let input = dir.join(format!("source.{format}"));
        for content in [
            "time,V(out)\r\n0,1\r\n1,2\r\n",
            "\"time\",V(out)\r\n0,1\r\n1,2\r\n",
            "signal,value\r\nV(out),1\r\n\u{feff}V(other),2\r\n",
            "\"signal\",\"value\"\r\nV(out),1\r\n\u{feff}V(other),2\r\n",
        ] {
            let content = content.replace(',', &separator.to_string());
            std::fs::write(&input, &content).unwrap();
            convert(&input, &reference, "json", &[]);
            let expected = common::read_json(&reference);
            for prefix in ["\u{feff}", "\u{feff}\r\n"] {
                std::fs::write(&input, format!("{prefix}{content}")).unwrap();
                convert(&input, &recovered, "json", &[]);
                assert_eq!(common::read_json(&recovered), expected, "{format}");
                rspice(&[
                    "compare",
                    input.to_str().unwrap(),
                    reference.to_str().unwrap(),
                ]);
            }
        }
    }
}

#[test]
fn authored_leading_feff_survives_delimited_export_and_import() {
    let dir = test_dir("authored_feff");
    let source = dir.join("source.json");
    let original = serde_json::json!({
        "analysis": "converted", "plot_name": "Converted Data",
        "scale": {"name": "\u{feff}time", "type": "value", "values": [0.0,1.0]},
        "signals": [{"name": "\u{feff}signal", "type": "value", "values": [2.0,3.0]}],
    });
    std::fs::write(&source, serde_json::to_vec(&original).unwrap()).unwrap();
    for format in ["csv", "tsv"] {
        let encoded = dir.join(format!("authored.{format}"));
        let recovered = dir.join("recovered.json");
        convert(&source, &encoded, format, &[]);
        let content = std::fs::read_to_string(&encoded).unwrap();
        assert!(content.starts_with("\"\u{feff}time\""));
        for prefix in ["", "\u{feff}"] {
            std::fs::write(&encoded, format!("{prefix}{content}")).unwrap();
            convert(&encoded, &recovered, "json", &[]);
            let actual = common::read_json(&recovered);
            assert_eq!(actual["scale"], original["scale"], "{format}");
            assert_eq!(actual["signals"], original["signals"], "{format}");
        }
    }
}

#[test]
fn variable_and_range_filters_apply() {
    let dir = test_dir("filters");
    let raw = simulate(&dir, TRAN_DECK, "raw", "tran.raw");

    let filtered = dir.join("filtered.csv");
    convert(
        &raw,
        &filtered,
        "csv",
        &[
            "--variables",
            "V(OUT)",
            "--start",
            "50e-6",
            "--stop",
            "150e-6",
        ],
    );

    let (header, rows) = read_csv(&filtered);
    assert_eq!(header.len(), 2, "expected scale + one column: {header:?}");
    assert!(header[1].eq_ignore_ascii_case("V(OUT)"));
    assert!(!rows.is_empty());
    for row in &rows {
        assert!(
            row[0] >= 50e-6 - 1e-12 && row[0] <= 150e-6 + 1e-12,
            "row outside requested range: t={}",
            row[0]
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unknown_variable_filter_is_an_error() {
    let dir = test_dir("bad_filter");
    let raw = simulate(&dir, TRAN_DECK, "raw", "tran.raw");

    let out = dir.join("out.csv");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "convert",
            raw.to_str().unwrap(),
            out.to_str().unwrap(),
            "--to",
            "csv",
            "--variables",
            "V(NOSUCHNODE)",
        ])
        .output()
        .expect("run rspice");
    assert!(!output.status.success(), "unknown variable must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("available variables"),
        "error should list available variables: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_json_shape_is_rejected_before_conversion() {
    let dir = test_dir("bad_json_shape");
    let input = dir.join("bad.json");
    let output_path = dir.join("out.csv");
    std::fs::write(
        &input,
        r#"{
  "analysis": "transient",
  "scale": { "name": "time", "values": [0.0, 1e-6] },
  "signals": [
    { "name": "V(OUT)", "values": [1.0] },
    { "name": "I(V1)", "real": [0.0, 0.1], "imag": [0.0] }
  ]
}
"#,
    )
    .expect("write malformed json");

    let command_output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "convert",
            input.to_str().unwrap(),
            output_path.to_str().unwrap(),
            "--to",
            "csv",
        ])
        .output()
        .expect("run rspice");
    assert!(
        !command_output.status.success(),
        "mismatched JSON waveform lengths must fail"
    );
    let stderr = String::from_utf8_lossy(&command_output.stderr);
    assert!(
        stderr.contains("V(OUT)") && stderr.contains("expected 2"),
        "error should name the first malformed signal and expected length: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Every artifact that carries the event timelines converts to the same dump.
///
/// The rawfile's event plots and the typed result document's `digitalTraces` /
/// `realTraces` are two spellings of one history, and `run -f vcd` projects
/// that history directly. All three must agree byte for byte, or "convert to
/// VCD" would mean something different depending on which file was kept.
#[test]
fn every_carrier_of_the_event_history_converts_to_the_same_dump() {
    let dir = test_dir("vcd_sources");
    let published = simulate(&dir, XSPICE_EVENT_DECK, "vcd", "run.vcd");
    let raw = simulate(&dir, XSPICE_EVENT_DECK, "raw", "run.raw");
    let ascii = simulate(&dir, XSPICE_EVENT_DECK, "ascii", "run.ascii.raw");
    let json = simulate(&dir, XSPICE_EVENT_DECK, "json", "run.json");

    let expected = std::fs::read(&published).expect("read the published dump");
    for (source, tag) in [(raw, "raw"), (ascii, "ascii"), (json, "json")] {
        let converted = dir.join(format!("from_{tag}.vcd"));
        convert(&source, &converted, "vcd", &[]);
        assert_eq!(
            std::fs::read(&converted).expect("read the converted dump"),
            expected,
            "converting the {tag} artifact produced a different dump"
        );
    }

    // Reading a dump and writing it back normalises it and changes nothing
    // else, so the round trip is a fixed point.
    let normalised = dir.join("normalised.vcd");
    convert(&published, &normalised, "vcd", &[]);
    assert_eq!(
        std::fs::read(&normalised).expect("read the normalised dump"),
        expected
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn esave_all_exports_case_distinct_hdl_events_to_csv_and_vcd() {
    use rspice_core::io::{
        VcdBit::{One, Zero},
        VcdValue::{Logic, Real},
        parse_vcd_bytes_with_limits,
    };

    let dir = test_dir("hdl_case");
    let model = dir.join("dut.vams");
    std::fs::write(
        &model,
        r#"`timescale 1ns/1ps
module dut;
    reg state, State, __flag, stat$ok;
    reg [1:0] d, D;
    real t, T;
    initial begin
        state=0; State=1; __flag=1; stat$ok=0; d=1; D=2; t=0.25; T=0.5;
        #2 state=1; State=0;
    end
endmodule
"#,
    )
    .unwrap();
    let deck = format!(
        "* case-sensitive event traces\n.va \"{}\" module=dut\n\
         X1 dut\nV1 a 0 1\nR1 a 0 1k\n.esave all\n.tran 100p 4n 0 100p\n\
         .meas tran a1 find D(X1.state) at=1n\n.meas tran b1 find D(X1.State) at=1n\n\
         .meas tran a3 find D(X1.state) at=3n\n.meas tran b3 find D(X1.State) at=3n\n.end\n",
        model.display().to_string().replace('\\', "/")
    );
    let csv = std::fs::read_to_string(simulate(&dir, &deck, "csv", "run.csv")).unwrap();
    let mut rows = csv.lines().filter(|row| !row.starts_with('#'));
    let header = rows.next().unwrap();
    let first = rows.next().unwrap();
    let last = rows.next_back().unwrap();
    for (name, expected) in [
        ("D(X1.state)", [0.0, 1.0]),
        ("D(X1.State)", [1.0, 0.0]),
        ("D(X1.__flag)", [1.0; 2]),
        ("D(X1.stat$ok)", [0.0; 2]),
        ("D(X1.d[0])", [1.0; 2]),
        ("D(X1.D[0])", [0.0; 2]),
        ("E(X1.t)", [0.25; 2]),
        ("E(X1.T)", [0.5; 2]),
    ] {
        let index = header
            .split(',')
            .position(|column| column == name)
            .unwrap_or_else(|| panic!("missing {name} in {header}"));
        let values =
            [first, last].map(|row| row.split(',').nth(index).unwrap().parse::<f64>().unwrap());
        assert_eq!(values, expected, "{name}");
    }
    let dump = simulate(&dir, &deck, "vcd", "run.vcd");
    let document =
        parse_vcd_bytes_with_limits(&std::fs::read(dump).unwrap(), Default::default()).unwrap();
    for (name, expected) in [
        ("X1.d [1:0]", Logic(vec![Zero, One])),
        ("X1.D [1:0]", Logic(vec![One, Zero])),
        ("X1.state", Logic(vec![Zero])),
        ("X1.State", Logic(vec![One])),
        ("X1.__flag", Logic(vec![One])),
        ("X1.stat$ok", Logic(vec![Zero])),
        ("X1.t", Real(0.25)),
        ("X1.T", Real(0.5)),
    ] {
        let signal = document
            .signals
            .iter()
            .find(|signal| signal.variables[0].name == name)
            .unwrap_or_else(|| panic!("missing {name} in {document:?}"));
        assert_eq!(signal.changes[0].value, expected, "{name}");
    }

    // A typed result retains both the event timelines and the sampled real
    // columns. Exercise exact selection on each representation.
    let typed = simulate(&dir, &deck, "json", "run.json");
    let selected = dir.join("selected.vcd");
    for (args, name, value) in [
        (
            vec!["--variables", "X1.d"],
            "X1.d [1:0]",
            Logic(vec![Zero, One]),
        ),
        (
            vec!["--expand-buses", "--variables", "X1.D[1]"],
            "X1.D[1]",
            Logic(vec![One]),
        ),
    ] {
        convert(&typed, &selected, "vcd", &args);
        let doc =
            parse_vcd_bytes_with_limits(&std::fs::read(&selected).unwrap(), Default::default())
                .unwrap();
        assert_eq!(doc.signals.len(), 1);
        assert_eq!(doc.signals[0].variables[0].name, name);
        assert_eq!(doc.signals[0].changes[0].value, value);
    }
    let real = dir.join("real.csv");
    convert(&typed, &real, "csv", &["--variables", "e(X1.T)"]);
    let table = std::fs::read_to_string(real).unwrap();
    assert_eq!(table.lines().next().unwrap(), "time,E(X1.T)");
    assert_eq!(
        table
            .lines()
            .nth(1)
            .unwrap()
            .split(',')
            .nth(1)
            .unwrap()
            .parse::<f64>()
            .unwrap(),
        0.5
    );
}

/// A run that declares a bus publishes it as one vector, on every carrier.
///
/// The declaration is the only thing about a vector port that the member node
/// names cannot state: `COUNT#1` and `COUNT#0` are two conductors until
/// something says they are one two-bit word with bit one first. The rawfile
/// and the typed document have carried that declaration since the contract
/// landed; the dump used to drop it and write two scalar wires, which made one
/// run's three exports disagree about what a word is — and made the command
/// line disagree with `TransientResult.to_vcd()` and `WasmResultHandle.toVcd()`,
/// which are the same core projection.
#[test]
fn a_declared_bus_reaches_every_carrier_as_one_vector() {
    let dir = test_dir("vcd_bus_sources");
    let deck = bus_deck(&dir);
    let published = simulate(&dir, &deck, "vcd", "run.vcd");
    let expected = std::fs::read_to_string(&published).expect("read the published dump");

    assert!(
        expected.contains("$var wire 2 ! COUNT [1:0] $end"),
        "the bus is one vector variable of its own width: {expected}"
    );
    assert!(
        !expected.contains("COUNT#"),
        "a member's content is in the vector, so its scalar is not beside it: {expected}"
    );
    for word in ["b00 !", "b01 !", "b10 !", "b11 !"] {
        assert!(
            expected.contains(word),
            "the two-bit counter counts through {word}: {expected}"
        );
    }

    // Every artifact of the same run converts to the same dump. Before this,
    // only the dump differed — and it was the one a logic viewer reads.
    for (format, name) in [
        ("raw", "run.raw"),
        ("ascii", "run.ascii.raw"),
        ("json", "run.json"),
    ] {
        let source = simulate(&dir, &deck, format, name);
        let converted = dir.join(format!("from_{format}.vcd"));
        convert(&source, &converted, "vcd", &[]);
        assert_eq!(
            std::fs::read_to_string(&converted).expect("read the converted dump"),
            expected,
            "the {format} artifact's declaration reached the dump differently"
        );
    }

    // A table carries no declaration, only the members' D(node) columns, so
    // its dump has one scalar per member. `convert --help` said every
    // artifact of one run converted to the same dump; it now says this.
    let table = simulate(&dir, &deck, "csv", "run.csv");
    let from_table = dir.join("from_csv.vcd");
    convert(&table, &from_table, "vcd", &[]);
    let text = std::fs::read_to_string(&from_table).expect("read the table's dump");
    assert!(!text.contains("$var wire 2"), "{text}");
    let help = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["convert", "--help"])
        .output()
        .expect("run rspice");
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(
        help.contains("one scalar per member") && !help.contains("every artifact of one run"),
        "{help}"
    );

    // Reading a vector back and writing it again is a fixed point: the `$var`
    // becomes an imported declaration over synthesized `name[k]` members,
    // which project back to the same vector.
    let normalised = dir.join("normalised.vcd");
    convert(&published, &normalised, "vcd", &[]);
    assert_eq!(
        std::fs::read_to_string(&normalised).expect("read the normalised dump"),
        expected,
        "a dump carrying a vector is not a fixed point of convert"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Whichever artifact of one run is read, a bus reaches a table as its bits.
///
/// A `D(node)` column is one conductor per column and always was; converting a
/// bus-declaring artifact to CSV therefore writes the flattened member columns
/// the grid already holds, and the declaration is simply not a thing a table
/// has a place for. A dump's own vector expands the same way, because the
/// alternative — one packed unsigned column — made the CSV of a run depend on
/// which of its artifacts had been kept.
///
/// The two artifacts do *not* agree on the member names, and cannot: a rawfile
/// carries the deck's own node names, and a dump carries only the range its
/// `$var` declares, so its members are that range's bit-selects. Nor do they
/// agree on the rows: a rawfile holds the analysis grid and a dump holds the
/// ticks something changed at. What they now agree on is the shape — one
/// column per bit, holding the same flattened `0`/`1`/`0.5`.
#[test]
fn a_bus_reaches_a_table_as_one_column_per_bit_from_either_artifact() {
    let dir = test_dir("vcd_bus_table");
    let deck = bus_deck(&dir);
    let raw = simulate(&dir, &deck, "raw", "run.raw");

    let grid = dir.join("grid.csv");
    // Choose the sampled analysis grid explicitly; the other plots carry exact events.
    convert(&raw, &grid, "csv", &["--section", "Transient Analysis"]);
    let (header, _) = read_csv(&grid);
    for member in ["D(COUNT#1)", "D(COUNT#0)"] {
        assert!(
            header
                .iter()
                .any(|column| column.eq_ignore_ascii_case(member)),
            "a table carries the members, one column each: {header:?}"
        );
    }
    assert!(
        !header.iter().any(|column| column.contains("[1:0]")),
        "a table has no place for a declaration: {header:?}"
    );

    // The same run's dump expands the bus under its bit-select names, with no
    // packed word. A converted output's private event endpoint
    // (`X1.COUNT__EVENT_1`) is kept by default only where several drivers
    // share one electrical net; with one driver it repeats its bus bit.
    let dump = simulate(&dir, &deck, "vcd", "run.vcd");
    let from_dump = dir.join("from_dump.csv");
    convert(&dump, &from_dump, "csv", &[]);
    let (header, rows) = read_csv(&from_dump);
    assert!(
        !header.iter().any(|column| column.contains("[1:0]")),
        "no packed word survives on this route either: {header:?}"
    );
    let digital: Vec<&String> = header
        .iter()
        .filter(|column| column.starts_with("D("))
        .collect();
    assert_eq!(
        digital,
        vec!["D(COUNT[1])", "D(COUNT[0])"],
        "the bus bits and nothing else: {header:?}"
    );

    let msb = header
        .iter()
        .position(|column| column == "D(COUNT[1])")
        .expect("the msb column");
    let lsb = header
        .iter()
        .position(|column| column == "D(COUNT[0])")
        .expect("the lsb column");
    assert_eq!(
        rows.iter().map(|row| row[msb]).collect::<Vec<_>>(),
        vec![0.0, 0.0, 1.0, 1.0],
        "a two-bit counter's high bit over 00, 01, 10, 11"
    );
    assert_eq!(
        rows.iter().map(|row| row[lsb]).collect::<Vec<_>>(),
        vec![0.0, 1.0, 0.0, 1.0],
        "and its low bit"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `--variables` reaches a bus by its name, its range, or one of its bits.
///
/// The bare bus name is not one of the vector variable's own spellings — it is
/// declared `COUNT [1:0]` — so without the bus grammar the obvious thing to
/// type would have failed. The selections below are typed in lower case,
/// which a bus name answers to as the deck's own names do. A bit-select does
/// select, and takes the whole word with it, because a `$var` is as wide as it
/// is declared and no dump carries one bit of one; that is said out loud
/// rather than done quietly.
#[test]
fn a_bus_is_selected_by_its_name_its_range_or_any_of_its_bits() {
    let dir = test_dir("vcd_bus_variables");
    let deck = bus_deck(&dir);
    let published = simulate(&dir, &deck, "vcd", "run.vcd");

    for (tag, want) in [
        ("name", "count"),
        ("range", "count[1:0]"),
        ("spaced", "count [1:0]"),
        ("column", "D(count [1:0])"),
    ] {
        let filtered = dir.join(format!("by_{tag}.vcd"));
        convert(&published, &filtered, "vcd", &["--variables", want]);
        let text = std::fs::read_to_string(&filtered).expect("read the filtered dump");
        assert!(
            text.contains("$var wire 2 ! COUNT [1:0] $end"),
            "'{want}' must select the vector: {text}"
        );
    }

    // One bit keeps the word, and says why.
    let one_bit = dir.join("by_bit.vcd");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "convert",
            published.to_str().unwrap(),
            one_bit.to_str().unwrap(),
            "--to",
            "vcd",
            "--variables",
            "count[0]",
        ])
        .output()
        .expect("run rspice");
    assert!(
        output.status.success(),
        "a bit of a declared bus is a variable"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("count[0]") && stderr.contains("whole"),
        "widening the selection must be stated: {stderr}"
    );
    let text = std::fs::read_to_string(&one_bit).expect("read the dump");
    assert!(
        text.contains("$var wire 2 ! COUNT [1:0] $end"),
        "the vector is kept whole: {text}"
    );

    // An index the range does not cover is still an unknown variable.
    let missing = dir.join("by_missing_bit.vcd");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "convert",
            published.to_str().unwrap(),
            missing.to_str().unwrap(),
            "--to",
            "vcd",
            "--variables",
            "count[7]",
        ])
        .output()
        .expect("run rspice");
    assert!(
        !output.status.success(),
        "bit 7 of a two-bit bus is nothing"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("available variables"),
        "the refusal should list what the dump has"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `--expand-buses` writes the members as scalars and no vector beside them.
///
/// This is the shape the command line wrote before a bus could be declared at
/// all, kept for a reader that cannot take a vector. Nothing about the values
/// is lost by it — a scalar `$var` carried no strength either — and what it
/// costs is the declaration, which a dump of N one-bit wires has no place for.
#[test]
fn expanding_a_bus_writes_its_members_as_the_scalars_a_dump_had_before() {
    let dir = test_dir("vcd_bus_expanded");
    let deck = bus_deck(&dir);

    let expanded = dir.join("run.expanded.vcd");
    let deck_path = dir.join("deck.sp");
    std::fs::write(&deck_path, &deck).expect("write deck");
    rspice(&[
        "run",
        deck_path.to_str().unwrap(),
        "-o",
        expanded.to_str().unwrap(),
        "-f",
        "vcd",
        "--expand-buses",
    ]);
    let expected = std::fs::read_to_string(&expanded).expect("read the expanded dump");
    assert!(
        expected.contains("$var wire 1 ! COUNT#1 $end")
            && expected.contains("$var wire 1 \" COUNT#0 $end"),
        "each member is its own one-bit wire, under the node name the run recorded: {expected}"
    );
    assert!(
        !expected.contains("wire 2"),
        "and no vector is written beside them: {expected}"
    );

    // Every other carrier of the same run expands identically.
    for (format, name) in [
        ("raw", "run.raw"),
        ("ascii", "run.ascii.raw"),
        ("json", "run.json"),
    ] {
        let source = simulate(&dir, &deck, format, name);
        let converted = dir.join(format!("expanded_{format}.vcd"));
        convert(&source, &converted, "vcd", &["--expand-buses"]);
        assert_eq!(
            std::fs::read_to_string(&converted).expect("read the expanded dump"),
            expected,
            "the {format} artifact expanded differently"
        );
    }

    // Expanding a dump that already carries the vector splits it into VCD's
    // own bit-select names, because the dump never carried the deck's.
    let published = simulate(&dir, &deck, "vcd", "run.vcd");
    let split = dir.join("expanded_vcd.vcd");
    convert(&published, &split, "vcd", &["--expand-buses"]);
    let text = std::fs::read_to_string(&split).expect("read the split dump");
    assert!(
        text.contains("$var wire 1 ! COUNT[1] $end")
            && text.contains("$var wire 1 \" COUNT[0] $end")
            && !text.contains("wire 2"),
        "a vector read back expands to its own bit-selects: {text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn expanded_native_bus_selections_retain_authored_member_names_and_histories() {
    let dir = test_dir("expanded_native_bus_selection");
    let deck = bus_deck(&dir);
    for (format, name) in [
        ("raw", "run.raw"),
        ("ascii", "run.ascii.raw"),
        ("json", "run.json"),
    ] {
        let source = simulate(&dir, &deck, format, name);
        let complete = dir.join("complete.vcd");
        convert(&source, &complete, "vcd", &["--expand-buses"]);
        let expected = rspice_core::io::parse_vcd_bytes_with_limits(
            &std::fs::read(&complete).expect("read the VCD file"),
            Default::default(),
        )
        .unwrap();
        for (selector, count) in [
            ("count", 2),
            ("D(count[1:0])", 2),
            ("count[0]", 1),
            ("D(count[0])", 1),
            ("COUNT#0", 1),
            ("D(COUNT#0)", 1),
        ] {
            let selected = dir.join("selected.vcd");
            convert(
                &source,
                &selected,
                "vcd",
                &["--expand-buses", "--variables", selector],
            );
            let document = rspice_core::io::parse_vcd_bytes_with_limits(
                &std::fs::read(&selected).expect("read the VCD file"),
                Default::default(),
            )
            .unwrap();
            assert_eq!(document.signals.len(), count, "{format}, {selector}");
            for signal in &document.signals {
                let name = &signal.variables[0].name;
                assert!(if count == 1 {
                    name == "COUNT#0"
                } else {
                    name == "COUNT#0" || name == "COUNT#1"
                });
                let original = expected
                    .signals
                    .iter()
                    .find(|original| original.variables == signal.variables)
                    .unwrap();
                assert_eq!(
                    signal.changes, original.changes,
                    "{format}, {selector}, {name}"
                );
                assert_eq!(document.timescale, expected.timescale);
            }
        }
    }
}

/// A dump written elsewhere keeps its own hierarchy when its buses expand.
///
/// Expanding is a reshaping of one variable, not a re-publication of the file:
/// the members stand where the vector stood, in the scope it stood in, and
/// every scalar beside them is untouched. Before this, expanding a foreign
/// dump reprojected the whole document — every variable came back under the
/// CLI's own `events` scope with its hierarchy flattened into a dotted name,
/// and the file's `$date` and `$version` were replaced by RSpice's.
#[test]
fn expanding_a_foreign_dump_keeps_its_scopes_dates_and_scalars() {
    let dir = test_dir("vcd_foreign_expand");
    let source = dir.join("foreign.vcd");
    std::fs::write(
        &source,
        "$date\n\tMon Sep  1 00:00:00 2026\n$end\n\
         $version\n\tForeign VCD writer 1.0\n$end\n\
         $timescale\n\t1 ns\n$end\n\
         $scope module top $end\n\
         $var wire 1 ! rst $end\n\
         $scope module core $end\n\
         $var wire 4 # data [3:0] $end\n\
         $var wire 1 $ clk $end\n\
         $upscope $end\n$upscope $end\n\
         $enddefinitions $end\n\
         #0\n$dumpvars\n0!\nb0000 #\n0$\n$end\n\
         #5\nb0011 #\n1$\n\
         #10\nb1010 #\n0$\n1!\n",
    )
    .expect("write the foreign dump");

    let expanded = dir.join("foreign.expanded.vcd");
    convert(&source, &expanded, "vcd", &["--expand-buses"]);
    let text = std::fs::read_to_string(&expanded).expect("read the expanded dump");

    assert!(
        text.contains("$scope module top $end") && text.contains("$scope module core $end"),
        "both source scopes survive: {text}"
    );
    assert!(
        !text.contains("$scope module events $end"),
        "and the CLI's own scope is not imposed on a document that had one: {text}"
    );
    for member in ["data[3]", "data[2]", "data[1]", "data[0]"] {
        assert!(
            text.lines().any(|line| {
                line.starts_with("$var wire 1 ") && line.ends_with(&format!(" {member} $end"))
            }),
            "member {member} is declared bare inside its own scope: {text}"
        );
    }
    assert!(
        !text.contains("core.data") && !text.contains("wire 4"),
        "no dotted name and no vector left behind: {text}"
    );
    assert!(
        text.contains("Foreign VCD writer 1.0") && text.contains("Mon Sep 1 00:00:00 2026"),
        "the source's own header survives a reshaping: {text}"
    );

    // The scalars keep their timelines, and a bit that did not move when its
    // neighbours did says nothing: `data` goes 0000 -> 0011 -> 1010, so bit 2
    // never changes and bit 1 changes once.
    let changes: Vec<&str> = text
        .lines()
        .skip_while(|line| *line != "$enddefinitions $end")
        .collect();
    let body = changes.join("\n");
    assert!(
        body.contains("#5") && body.contains("#10"),
        "both later ticks survive: {body}"
    );

    // The plain conversion of the same file keeps the scopes too, so the flag
    // is now the only difference between the two.
    let plain = dir.join("foreign.plain.vcd");
    convert(&source, &plain, "vcd", &[]);
    let plain_text = std::fs::read_to_string(&plain).expect("read the plain dump");
    assert!(
        plain_text.contains("$scope module top $end")
            && plain_text.contains("$var wire 4 ")
            && !plain_text.contains("$scope module events $end"),
        "a plain conversion still writes the vector, in the same scopes: {plain_text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `--expand-buses` is about the VCD grammar, so every other format refuses it.
///
/// A table already writes each member as its own `D(node)` column, so
/// accepting the flag there would mean accepting it as a no-op — which is how
/// a caller comes to believe a flag did something.
#[test]
fn expanding_buses_is_refused_by_name_for_any_output_that_is_not_a_dump() {
    let dir = test_dir("vcd_bus_expand_refusal");
    let deck = bus_deck(&dir);
    let raw = simulate(&dir, &deck, "raw", "run.raw");

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "convert",
            raw.to_str().unwrap(),
            dir.join("nope.csv").to_str().unwrap(),
            "--to",
            "csv",
            "--expand-buses",
        ])
        .output()
        .expect("run rspice");
    assert!(!output.status.success(), "csv has no vector to expand");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--expand-buses") && stderr.contains("csv"),
        "the refusal must name the flag and the format: {stderr}"
    );

    // And on the run side, before the deck is even simulated.
    let deck_path = dir.join("deck.sp");
    std::fs::write(&deck_path, &deck).expect("write deck");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "run",
            deck_path.to_str().unwrap(),
            "-o",
            dir.join("nope2.csv").to_str().unwrap(),
            "-f",
            "csv",
            "--expand-buses",
        ])
        .output()
        .expect("run rspice");
    assert!(!output.status.success(), "csv has no vector to expand");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--expand-buses"),
        "the run side refuses by name too"
    );
    assert!(
        !dir.join("nope2.csv").exists(),
        "a refused run leaves no artifact behind"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A rawfile's event plots survive the trip out through a dump and back into a
/// table: the same nodes, the same times, the same levels.
///
/// The drive band does not, and that is the documented cost: VCD has four bit
/// states and no strength, so every level comes back strongly driven.
#[test]
fn event_plots_reach_a_table_through_a_dump_with_only_the_drive_band_lost() {
    use rspice_core::execution::{digital_value_from_vcd_bit, digital_value_to_vcd_bit};
    use rspice_core::io::{VcdSignalKind, VcdValue};
    use rspice_core::xspice::DigitalStrength;

    let dir = test_dir("vcd_event_roundtrip");
    let raw = simulate(&dir, XSPICE_EVENT_DECK, "raw", "run.raw");
    let history = rspice_core::execution::decode_event_plots(
        &rspice_core::io::parse_raw_plots_bytes_with_limits(
            &std::fs::read(&raw).expect("read the raw file"),
            rspice_core::ResourceLimits::default(),
        )
        .expect("read the rawfile's plots"),
    )
    .expect("decode the event plots");

    let dump = dir.join("events.vcd");
    convert(&raw, &dump, "vcd", &[]);
    let document = rspice_core::io::parse_vcd_bytes_with_limits(
        &std::fs::read(&dump).expect("read the VCD file"),
        Default::default(),
    )
    .expect("read the dump");

    for trace in &history.digital_traces {
        let signal = document
            .signals
            .iter()
            .find(|signal| {
                signal.variables[0]
                    .name
                    .eq_ignore_ascii_case(&trace.node_name)
            })
            .unwrap_or_else(|| panic!("'{}' is missing from the dump", trace.node_name));
        assert_eq!(signal.kind, VcdSignalKind::Logic);
        assert_eq!(signal.changes.len(), trace.points.len());
        for (change, point) in signal.changes.iter().zip(&trace.points) {
            let VcdValue::Logic(bits) = &change.value else {
                panic!("a digital node is logic: {change:?}");
            };
            assert_eq!(bits.as_slice(), [digital_value_to_vcd_bit(point.value)]);
            let recovered = digital_value_from_vcd_bit(bits[0]);
            assert_eq!(
                recovered.to_bool(),
                point.value.to_bool(),
                "the level must survive the dump"
            );
            assert!(
                matches!(
                    recovered.strength,
                    DigitalStrength::Strong | DigitalStrength::HighZ
                ),
                "the drive band is not in the file; a level comes back driven: {recovered:?}"
            );
        }
    }

    // The table form is the dump's own ticks, held between changes, under the
    // column spelling every other RSpice surface uses.
    let table = dir.join("events.csv");
    convert(&dump, &table, "csv", &[]);
    let (header, rows) = common::read_numeric_csv(&table);
    assert_eq!(header[0], "time");
    let digital = header
        .iter()
        .position(|column| column.eq_ignore_ascii_case("D(d)"))
        .unwrap_or_else(|| panic!("the digital node is a D() column: {header:?}"));
    let real = header
        .iter()
        .position(|column| column.eq_ignore_ascii_case("E(rnode)"))
        .unwrap_or_else(|| panic!("the real node is an E() column: {header:?}"));

    let ticks: std::collections::BTreeSet<u64> = document
        .signals
        .iter()
        .flat_map(|signal| signal.changes.iter().map(|change| change.tick))
        .collect();
    assert_eq!(
        rows.len(),
        ticks.len(),
        "one row per distinct tick: {header:?}"
    );
    let period = document.timescale.seconds();
    let real_history = &document
        .signals
        .iter()
        .find(|signal| signal.variables[0].name.eq_ignore_ascii_case("rnode"))
        .unwrap()
        .changes;
    for (row, tick) in rows.iter().zip(&ticks) {
        assert_eq!(
            row[0],
            Some(*tick as f64 * period),
            "time is tick times period"
        );
        let expected = real_history
            .iter()
            .rev()
            .find(|change| change.tick <= *tick)
            .map(|change| match change.value {
                VcdValue::Real(value) => value,
                _ => panic!("real event carries a real value"),
            });
        assert_eq!(row[real], expected, "real state at tick {tick}");
    }
    assert!(
        rows.iter().any(|row| row[digital] == Some(0.0))
            && rows.iter().any(|row| row[digital] == Some(1.0))
            && rows.iter().any(|row| row[digital] == Some(0.5)),
        "the bridged node is low, high, and unknown in turn"
    );
    assert!(
        rows.iter()
            .any(|row| row[real].is_some_and(|value| value != 0.0)),
        "the real node's values are carried as themselves"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn selecting_a_raw_event_plot_preserves_every_xspice_state() {
    let dir = test_dir("raw_event_section");
    let event = dir.join("event.raw");
    let mut text = "Title: States\nPlotname: Digital Events (rspice-digital-events/1)\nFlags: real double\nNo. Variables: 2\nNo. Points: 13\nVariables:\n0 time time\n1 D(clk) digital\nValues:\n".to_string();
    for code in 0..13 {
        text.push_str(&format!("{code} {code}e-9 {code}\n"));
    }
    std::fs::write(&event, &text).unwrap();
    let expected = dir.join("expected.vcd");
    convert(&event, &expected, "vcd", &[]);
    let expected = rspice_core::io::parse_vcd_bytes_with_limits(
        &std::fs::read(&expected).expect("read the VCD file"),
        Default::default(),
    )
    .unwrap();
    assert_eq!(expected.signals[0].changes.len(), 13);
    let multi = dir.join("multi.raw");
    std::fs::write(&multi, format!("Title: Grid\nPlotname: Transient Analysis\nFlags: real double\nNo. Variables: 2\nNo. Points: 1\nVariables:\n0 time time\n1 V(out) voltage\nValues:\n0 0 1\n{text}")).unwrap();
    for section in ["2", "Digital Events (rspice-digital-events/1)"] {
        let selected = dir.join("selected.vcd");
        convert(&multi, &selected, "vcd", &["--section", section]);
        let actual = rspice_core::io::parse_vcd_bytes_with_limits(
            &std::fs::read(&selected).expect("read the VCD file"),
            Default::default(),
        )
        .unwrap();
        assert_eq!(actual.timescale, expected.timescale);
        assert_eq!(actual.signals, expected.signals);
    }
}

#[test]
fn selecting_a_raw_bus_plot_keeps_its_declaration_and_expansion() {
    let dir = test_dir("raw_bus_section");
    let raw = simulate(&dir, &bus_deck(&dir), "raw", "bus.raw");
    for expand in [false, true] {
        let expected = dir.join("expected.vcd");
        let selected = dir.join("selected.vcd");
        let mut args = vec!["--variables", "count"];
        if expand {
            args.push("--expand-buses");
        }
        convert(&raw, &expected, "vcd", &args);
        args.extend(["--section", "Digital Bus (rspice-digital-bus/1)"]);
        convert(&raw, &selected, "vcd", &args);
        let expected = rspice_core::io::parse_vcd_bytes_with_limits(
            &std::fs::read(&expected).expect("read the VCD file"),
            Default::default(),
        )
        .unwrap();
        let actual = rspice_core::io::parse_vcd_bytes_with_limits(
            &std::fs::read(&selected).expect("read the VCD file"),
            Default::default(),
        )
        .unwrap();
        assert_eq!(actual.timescale, expected.timescale);
        assert_eq!(actual.signals, expected.signals);
    }
}

/// A source with no event section converts from the grid columns instead, and
/// says what that costs.
#[test]
fn a_grid_digital_column_converts_to_a_dump_one_change_at_a_time() {
    use rspice_core::io::{VcdBit, VcdSignalKind, VcdValue};

    let dir = test_dir("vcd_from_grid");
    let input = dir.join("grid.csv");
    std::fs::write(
        &input,
        "time,V(out),D(clk),E(level)\n\
         0,1.0,0,0.25\n\
         1e-9,1.0,0,0.25\n\
         2e-9,1.0,1,0.5\n\
         3e-9,1.0,0.5,0.5\n",
    )
    .expect("write a grid table");

    let dump = dir.join("grid.vcd");
    convert(&input, &dump, "vcd", &[]);
    let document = rspice_core::io::parse_vcd_bytes_with_limits(
        &std::fs::read(&dump).expect("read the VCD file"),
        Default::default(),
    )
    .expect("read the dump");

    assert_eq!(
        document.signals.len(),
        2,
        "the analog column is not an event timeline: {document:?}"
    );
    let clk = document
        .signals
        .iter()
        .find(|signal| signal.variables[0].name == "clk")
        .expect("the digital column");
    assert_eq!(clk.kind, VcdSignalKind::Logic);
    assert_eq!(
        clk.changes
            .iter()
            .map(|change| (change.tick, change.value.clone()))
            .collect::<Vec<_>>(),
        vec![
            (0, VcdValue::Logic(vec![VcdBit::Zero])),
            (2, VcdValue::Logic(vec![VcdBit::One])),
            (3, VcdValue::Logic(vec![VcdBit::Unknown])),
        ],
        "0, 1 and 0.5 become 0, 1 and x, once per level held"
    );

    let level = document
        .signals
        .iter()
        .find(|signal| signal.variables[0].name == "level")
        .expect("the real column");
    assert_eq!(level.kind, VcdSignalKind::Real);
    assert_eq!(
        level
            .changes
            .iter()
            .map(|change| (change.tick, change.value.clone()))
            .collect::<Vec<_>>(),
        vec![(0, VcdValue::Real(0.25)), (2, VcdValue::Real(0.5)),]
    );

    for format in ["json", "raw", "ascii", "hdf5", "tsv"] {
        let intermediate = dir.join(format!("grid.{format}"));
        convert(&input, &intermediate, format, &[]);
        let recovered = dir.join("recovered.vcd");
        convert(&intermediate, &recovered, "vcd", &[]);
        let actual = rspice_core::io::parse_vcd_bytes_with_limits(
            &std::fs::read(&recovered).expect("read the VCD file"),
            Default::default(),
        )
        .unwrap();
        assert_eq!(actual.timescale, document.timescale, "{format}");
        assert_eq!(actual.signals, document.signals, "{format}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn typed_json_without_events_reports_missing_event_data() {
    let dir = test_dir("typed_json_grid_fallback");
    let input = simulate(&dir, TRAN_DECK, "json", "source.json");
    let grid = dir.join("grid.csv");
    convert(&input, &grid, "csv", &[]);
    let destination = dir.join("protected.vcd");
    std::fs::write(&destination, "predecessor").unwrap();
    for source in [&input, &grid] {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "convert"])
            .arg(source)
            .arg(&destination)
            .args(["--to", "vcd"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no digital or real event data"),
            "{output:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "predecessor"
        );
    }
}

/// `--variables` and `--start`/`--stop` subset a dump the way they subset a
/// table.
#[test]
fn variable_and_range_filters_apply_to_a_dump() {
    let dir = test_dir("vcd_filters");
    let published = simulate(&dir, XSPICE_EVENT_DECK, "vcd", "run.vcd");

    let filtered = dir.join("filtered.vcd");
    convert(
        &published,
        &filtered,
        "vcd",
        &["--variables", "d", "--start", "5e-9"],
    );
    let document = rspice_core::io::parse_vcd_bytes_with_limits(
        &std::fs::read(&filtered).expect("read the VCD file"),
        Default::default(),
    )
    .expect("read the filtered dump");
    assert_eq!(document.signals.len(), 1, "only one node was asked for");
    assert!(
        document.signals[0].variables[0]
            .name
            .eq_ignore_ascii_case("d")
    );
    let period = document.timescale.seconds();
    assert!(
        !document.signals[0].changes.is_empty(),
        "the node still changes after 5 ns"
    );
    for change in &document.signals[0].changes {
        assert!(
            change.tick as f64 * period >= 5e-9,
            "a change before the requested start survived: {change:?}"
        );
    }

    let out = dir.join("unknown.vcd");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "convert",
            published.to_str().unwrap(),
            out.to_str().unwrap(),
            "--to",
            "vcd",
            "--variables",
            "nosuchnode",
        ])
        .output()
        .expect("run rspice");
    assert!(!output.status.success(), "an unknown node must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("available variables") && stderr.contains("D(D)"),
        "the refusal should list the dump's own columns: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A table with no event column has no dump to write, and says so rather than
/// publishing an empty one.
#[test]
fn an_analog_only_table_has_no_dump_to_write() {
    let dir = test_dir("vcd_no_events");
    let csv = simulate(&dir, TRAN_DECK, "csv", "tran.csv");
    let out = dir.join("tran.vcd");

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "convert",
            csv.to_str().unwrap(),
            out.to_str().unwrap(),
            "--to",
            "vcd",
        ])
        .output()
        .expect("run rspice");
    assert!(!output.status.success(), "there is nothing to dump");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("D(node)/E(node)"),
        "the refusal should say what a dump is made of: {stderr}"
    );
    assert!(!out.exists(), "a refused conversion leaves no file behind");

    let _ = std::fs::remove_dir_all(&dir);
}

/// One sample is a result, and none is not.
///
/// An operating point is a single point by construction, so a two-sample
/// minimum would have to make an exception for the one analysis whose result
/// is always one sample. The command line has no such minimum: every table
/// format writes the point and reads it back, which is the whole rule, stated
/// once in `waveform_io::MIN_RESULT_SAMPLES` and in `convert --help`.
///
/// Two of those six formats did not read back before this test existed, and
/// both failed on the *shape* of a one-point result rather than on its size:
///
/// - `raw` and `ascii` put the point index on a line of its own, so the
///   column-oriented body counted it as a value and ran out of file — "plot 1
///   ends before 25 remaining byte(s)";
/// - `csv` and `tsv` publish the transposed `signal,value` report, which the
///   numeric reader refused with "non-numeric value 'V(IN)' in column
///   'signal'".
///
/// So this is the round trip, not just the row count: the file has to come
/// back with its signals and their values.
///
/// The other half is that zero samples is refused *where the file is read*,
/// naming the coordinate. Before this it fell through to the clip check and
/// came back as "no data points remain after applying --start/--stop" on a
/// command line that had given neither flag.
#[test]
fn one_sample_survives_every_table_format_and_none_is_refused_by_name() {
    let dir = test_dir("single_sample");

    // The real one-point result, from the analysis that always produces one.
    // The divider puts 5 V on `in` and half of it on `out`.
    let op_deck = "* single point\nv1 in 0 dc 5\nr1 in out 1k\nr2 out 0 1k\n.op\n.end\n";
    for format in ["raw", "ascii", "csv", "tsv", "json", "hdf5"] {
        let published = simulate(&dir, op_deck, format, &format!("op.{format}"));
        let back = dir.join(format!("op_{format}.csv"));
        convert(&published, &back, "csv", &[]);
        let (header, rows) = read_csv(&back);
        assert_eq!(
            rows.len(),
            1,
            "the {format} artifact of an operating point reads back as one row: {header:?}"
        );
        let row = &rows[0];
        for (signal, expected) in [("V(IN)", 5.0), ("V(OUT)", 2.5)] {
            let column = header
                .iter()
                .position(|column| column.eq_ignore_ascii_case(signal))
                .unwrap_or_else(|| panic!("the {format} artifact lost {signal}: {header:?}"));
            assert!(
                (row[column] - expected).abs() < 1e-9,
                "the {format} artifact gave {signal} = {} instead of {expected}",
                row[column]
            );
        }
    }

    // And a coordinate with no samples at all is refused when it is read.
    let empty = dir.join("empty.csv");
    std::fs::write(&empty, "time,V(out)\n").expect("write the header-only table");
    let out = dir.join("empty.out.csv");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "convert",
            empty.to_str().unwrap(),
            out.to_str().unwrap(),
            "--to",
            "csv",
        ])
        .output()
        .expect("run rspice");
    assert!(!output.status.success(), "an empty table is not a result");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("carries no samples"),
        "the refusal should name what is missing: {stderr}"
    );
    assert!(
        !stderr.contains("--start"),
        "and must not blame a flag that was not given: {stderr}"
    );
    assert!(!out.exists(), "a refused conversion leaves no file behind");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ascii_raw_preserves_adjacent_f64_values() {
    let dir = test_dir("ascii_raw_precision");
    for (name, contents) in [(
        "real",
        "time,V(x)\n1.0000000000000002,1.0000000000000004\n2,2.2250738585072014e-308\n",
    )] {
        let source = dir.join(format!("{name}.csv"));
        let raw = dir.join(format!("{name}.raw"));
        let restored = dir.join(format!("{name}-restored.csv"));
        std::fs::write(&source, contents).unwrap();
        convert(&source, &raw, "ascii", &[]);
        convert(&raw, &restored, "csv", &[]);
        let expected = read_csv(&source).1;
        let actual = read_csv(&restored).1;
        for (expected, actual) in expected.iter().flatten().zip(actual.iter().flatten()) {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }
}

#[test]
fn complex_ascii_raw_roundtrips_both_layouts_at_full_precision() {
    let dir = test_dir("complex_ascii_raw");
    for (layout, values) in [
        (
            "row",
            "0\t1.0000000000000002,0\t1.0000000000000004,-1.0000000000000002\n1\t2,0\t2.2250738585072014e-308,5e-324\n",
        ),
        (
            "column",
            "0\t1.0000000000000002,0\n\t1.0000000000000004,-1.0000000000000002\n1\t2,0\n\t2.2250738585072014e-308,5e-324\n",
        ),
    ] {
        let raw = dir.join(format!("{layout}.raw"));
        let csv = dir.join(format!("{layout}.csv"));
        std::fs::write(&raw, format!("Title: AC\nPlotname: AC Analysis\nFlags: complex\nNo. Variables: 2\nNo. Points: 2\nVariables:\n0 frequency frequency\n1 I(v1) current\nValues:\n{values}")).unwrap();
        convert(&raw, &csv, "csv", &[]);
        let original = read_csv(&csv).1;
        assert_eq!(
            original[0],
            vec![1.0000000000000002, 1.0000000000000004, -1.0000000000000002]
        );
        assert_eq!(original[1], vec![2.0, 2.2250738585072014e-308, 5e-324]);
        convert(&csv, &raw, "ascii", &[]);
        convert(&raw, &csv, "csv", &[]);
        assert_eq!(read_csv(&csv).1, original);
    }
}

#[test]
fn complex_conversion_preserves_current_quantity_and_time_coordinate() {
    let dir = test_dir("complex_coordinate_quantity");
    let csv = dir.join("source.csv");
    let hdf5 = dir.join("result.h5");
    let raw = dir.join("result.raw");
    let restored = dir.join("restored.csv");
    std::fs::write(
        &csv,
        "time,Re(I(v1)),Im(I(v1))\n0,0.001,0.002\n1,0.003,0.004\n",
    )
    .unwrap();
    convert(&csv, &hdf5, "hdf5", &[]);
    convert(&hdf5, &raw, "ascii", &[]);
    let text = std::fs::read_to_string(&raw).unwrap();
    assert!(text.contains("time\ttime"), "{text}");
    assert!(
        text.to_ascii_lowercase().contains("i(v1)\tcurrent"),
        "{text}"
    );
    assert!(text.contains("Flags: complex"), "{text}");
    convert(&raw, &restored, "csv", &[]);
    assert_eq!(read_csv(&csv), read_csv(&restored));
}

#[test]
fn typed_event_json_honors_value_limits_before_selection_or_publication() {
    let dir = test_dir("typed_event_limits");
    let source = simulate(&dir, XSPICE_EVENT_DECK, "json", "source.json");
    let bytes = std::fs::read(&source).unwrap();
    let document = rspice_core::execution::AnalysisResultDocument::from_json(
        std::str::from_utf8(&bytes).unwrap(),
    )
    .unwrap();
    let count = document.total_value_count();
    assert!(count > 1);
    for resource in ["max_result_values", "max_external_data_values"] {
        let config = dir.join("limit.toml");
        std::fs::write(&config, format!("[resources]\n{resource}={}\n", count - 1)).unwrap();
        for operation in ["vcd", "csv", "compare", "bless"] {
            let destination = dir.join("destination.json");
            std::fs::write(&destination, "preserve output").unwrap();
            let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
            command
                .arg("--config")
                .arg(&config)
                .args(["--quiet", "--error-format", "json"]);
            if matches!(operation, "compare" | "bless") {
                command.arg("compare").arg(&source).arg(&destination);
                if operation == "bless" {
                    command.arg("--bless");
                }
            } else {
                command
                    .arg("convert")
                    .arg(&source)
                    .arg(&destination)
                    .args(["--to", operation]);
            }
            let output = command.output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(75),
                "{resource}, {operation}: {output:?}"
            );
            let report: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(report["error"]["code"], "resource_limit");
            assert_eq!(
                report["error"]["resource"],
                resource.strip_prefix("max_").unwrap()
            );
            assert_eq!(report["error"]["limit"], count - 1);
            assert_eq!(report["error"]["requested"], count);
            assert_eq!(report["error"]["path"], source.to_str().unwrap());
            assert_eq!(
                std::fs::read_to_string(&destination).unwrap(),
                "preserve output"
            );
        }
        std::fs::write(&config, format!("[resources]\n{resource}={count}\n")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .arg("--config")
            .arg(&config)
            .args(["--quiet", "convert"])
            .arg(&source)
            .arg(dir.join("accepted.vcd"))
            .args(["--to", "vcd"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{resource}: {output:?}");
    }
}

#[test]
fn typed_json_schema_cannot_be_bypassed_by_legacy_table_fields() {
    let dir = test_dir("typed_schema_dispatch");
    let source = simulate(&dir, XSPICE_EVENT_DECK, "json", "source.json");
    let mut value: serde_json::Value = common::read_json(&source);
    value["scale"] = serde_json::json!({"name":"time", "values":[0.0]});
    value["signals"] = serde_json::json!([]);
    value["schemaVersion"] = serde_json::json!(999);
    std::fs::write(&source, serde_json::to_vec(&value).unwrap()).unwrap();
    let destination = dir.join("destination.csv");
    std::fs::write(&destination, "preserve output").unwrap();
    for operation in ["csv", "vcd", "compare", "bless"] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
        command.arg("--quiet");
        if matches!(operation, "compare" | "bless") {
            command.arg("compare").arg(&source).arg(&destination);
            if operation == "bless" {
                command.arg("--bless");
            }
        } else {
            command
                .arg("convert")
                .arg(&source)
                .arg(&destination)
                .args(["--to", operation]);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success(), "{operation}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("999"),
            "{operation}: {output:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "preserve output"
        );
    }
}

#[test]
fn legacy_json_accepts_unrelated_schema_metadata() {
    let dir = test_dir("legacy_schema_metadata");
    let source = dir.join("source.json");
    let output = dir.join("converted.json");
    for schema in [
        serde_json::json!(1),
        serde_json::json!("custom"),
        serde_json::Value::Null,
    ] {
        let table = serde_json::json!({
            "schema":schema, "analysis":"custom",
            "scale":{"name":"time", "values":[0.0,1.0]},
            "signals":[{"name":"V(out)", "values":[2.0,3.0]}]
        });
        std::fs::write(&source, serde_json::to_vec(&table).unwrap()).unwrap();
        convert(&source, &output, "json", &[]);
        let actual = common::read_json(&output);
        assert_eq!(actual["scale"]["values"], table["scale"]["values"]);
        assert_eq!(
            actual["signals"][0]["values"],
            table["signals"][0]["values"]
        );
    }
}
