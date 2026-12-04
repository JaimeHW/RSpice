//! Every run mode must produce machine-readable output under `-o`:
//! .STEP sweeps, Monte Carlo samples, transfer function, pole-zero, and
//! sensitivity used to print summaries and discard the data.

mod common;

use common::{run_rspice, test_dir};

use std::path::PathBuf;

/// One named scalar from a typed result document.
///
/// A family whose result is a small set of named numbers publishes them as
/// document scalars rather than as series columns.
fn scalar_value(document: &serde_json::Value, name: &str) -> f64 {
    document["scalars"]
        .as_array()
        .expect("document scalars")
        .iter()
        .find(|scalar| scalar["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("missing scalar '{name}' in {document:#}"))["value"]["value"]
        .as_f64()
        .expect("numeric scalar")
}

fn write_deck(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write deck");
    path
}

#[test]
fn step_sweep_exports_table() {
    let dir = test_dir("step");
    let deck = write_deck(
        &dir,
        "step.sp",
        "* stepped divider\n\
         V1 in 0 5\n\
         R1 in out {rval}\n\
         R2 out 0 1k\n\
         .param rval=1k\n\
         .step param rval 1k 3k 1k\n\
         .end\n",
    );
    let out = dir.join("sweep.csv");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let csv = std::fs::read_to_string(&out).expect("step sweep table must be written");
    let mut lines = common::delimited_data_text(&csv, b',').lines();
    let header = lines.next().expect("header");
    assert!(
        header.to_uppercase().starts_with("RVAL"),
        "scale column should be the stepped parameter: {header}"
    );
    let rows: Vec<&str> = lines.collect();
    assert_eq!(rows.len(), 3, "three step values: {csv}");

    // 5V * 1k/(rval+1k): 2.5, 1.667, 1.25
    let vout_idx = header
        .split(',')
        .position(|c| c.eq_ignore_ascii_case("V(OUT)"))
        .expect("V(OUT) column");
    let vout_at = |row: &str| -> f64 { row.split(',').nth(vout_idx).unwrap().parse().unwrap() };
    assert!((vout_at(rows[0]) - 2.5).abs() < 1e-9);
    assert!((vout_at(rows[2]) - 1.25).abs() < 1e-9);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn monte_carlo_exports_samples_and_is_seed_deterministic() {
    let dir = test_dir("mc");
    let deck = write_deck(
        &dir,
        "mc.sp",
        "* divider for MC\n\
         V1 in 0 5\n\
         R1 in out {rtop}\n\
         R2 out 0 1k\n\
         .param rtop=1k\n\
         .op\n\
         .end\n",
    );

    let json_out = dir.join("mc.json");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--monte-carlo",
        "6",
        "--seed",
        "11",
        "--mc-spread",
        "0.05",
        "-o",
        json_out.to_str().unwrap(),
        "-f",
        "json",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&json_out).expect("mc json")).expect("parse");
    assert_eq!(json["resultKind"], "monte-carlo");
    assert_eq!(json["analysis"]["tag"], "mc-001");
    assert_eq!(scalar_value(&json, "completed_runs"), 6.0);
    assert_eq!(scalar_value(&json, "failed_runs"), 0.0);
    let variables = json["payload"]["statistics"]
        .as_array()
        .expect("statistics array");
    let vout = variables
        .iter()
        .find(|v| {
            v["name"]
                .as_str()
                .unwrap_or("")
                .eq_ignore_ascii_case("V(OUT)")
        })
        .expect("V(OUT) variable");
    assert_eq!(vout["samples"].as_array().unwrap().len(), 6);
    let std_dev = vout["standardDeviation"].as_f64().unwrap();
    assert!(
        std_dev > 1e-3,
        "5% spread must move the divider output, std={std_dev}"
    );

    // Same seed, same samples — byte-identical CSV exports.
    let csv_a = dir.join("a.csv");
    let csv_b = dir.join("b.csv");
    for out in [&csv_a, &csv_b] {
        let output = run_rspice(&[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "--monte-carlo",
            "4",
            "--seed",
            "42",
            "-o",
            out.to_str().unwrap(),
            "-f",
            "csv",
        ]);
        assert!(output.status.success());
    }
    assert_eq!(
        std::fs::read(&csv_a).unwrap(),
        std::fs::read(&csv_b).unwrap(),
        "same seed must reproduce identical samples"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn monte_carlo_zero_spread_exports_nominal_samples() {
    let dir = test_dir("mc_zero_spread");
    let deck = write_deck(
        &dir,
        "mc_zero.sp",
        "* deterministic MC divider\n\
         V1 in 0 5\n\
         R1 in out {rtop}\n\
         R2 out 0 1k\n\
         .param rtop=1k\n\
         .op\n\
         .end\n",
    );
    let json_out = dir.join("mc_zero.json");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--monte-carlo",
        "4",
        "--seed",
        "9",
        "--mc-spread",
        "0",
        "-o",
        json_out.to_str().unwrap(),
        "-f",
        "json",
    ]);
    assert!(
        output.status.success(),
        "zero-spread Monte Carlo should export deterministic nominal samples; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&json_out).expect("mc json")).expect("parse");
    let vout = json["payload"]["statistics"]
        .as_array()
        .expect("statistics array")
        .iter()
        .find(|v| {
            v["name"]
                .as_str()
                .unwrap_or("")
                .eq_ignore_ascii_case("V(OUT)")
        })
        .expect("V(OUT) variable");
    assert_eq!(vout["standardDeviation"].as_f64().unwrap(), 0.0);
    let samples = vout["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 4);
    assert!(
        samples
            .iter()
            .all(|sample| (sample.as_f64().unwrap() - 2.5).abs() < 1e-9)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_function_exports_scalars() {
    let dir = test_dir("tf");
    let deck = write_deck(
        &dir,
        "tf.sp",
        "* divider\n\
         V1 in 0 5\n\
         R1 in out 1k\n\
         R2 out 0 1k\n\
         .tf V(out) V1\n\
         .end\n",
    );
    let out = dir.join("tf.csv");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let csv = std::fs::read_to_string(out.with_file_name("tf.tf.csv").as_path())
        .or_else(|_| std::fs::read_to_string(&out))
        .expect("tf table");
    let mut lines = common::delimited_data_text(&csv, b',').lines();
    let header = lines.next().expect("header").to_lowercase();
    let row = lines.next().expect("data row");
    let col = |name: &str| -> f64 {
        let idx = header
            .split(',')
            .position(|c| c.contains(name))
            .unwrap_or_else(|| panic!("missing column {name} in {header}"));
        row.split(',').nth(idx).unwrap().parse().unwrap()
    };
    assert!((col("transfer_function") - 0.5).abs() < 1e-9);
    assert!((col("input_impedance") - 2000.0).abs() < 1e-6);
    assert!((col("output_impedance") - 500.0).abs() < 1e-6);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pole_zero_exports_complex_singularities() {
    let dir = test_dir("pz");
    // RC low-pass: single pole at -1/(RC) = -1e4 rad/s.
    let deck = write_deck(
        &dir,
        "rc.sp",
        "* rc\n\
         V1 in 0 SIN(0 1 1k)\n\
         R1 in out 1k\n\
         C1 out 0 100n\n\
         .end\n",
    );
    let out = dir.join("pz.csv");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--pz-input",
        "in",
        "--pz-output",
        "out",
        "-o",
        out.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let csv = std::fs::read_to_string(&out).expect("pz table");
    let data = common::delimited_data_text(&csv, b',');
    let mut reader = csv::Reader::from_reader(data.as_bytes());
    let re_idx = reader
        .headers()
        .unwrap()
        .iter()
        .position(|c| c == "Re(pole(1))")
        .unwrap();
    let row = reader.records().next().expect("data row").unwrap();
    let pole_re: f64 = row.get(re_idx).unwrap().parse().unwrap();
    assert!(
        (pole_re + 1e4).abs() < 1.0,
        "RC pole should be at -1e4 rad/s, got {pole_re}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pole_zero_explicit_current_transfer_preserves_current_port_contract() {
    let dir = test_dir("pz-current-parallel-voltage-source");
    let deck = write_deck(
        &dir,
        "voltage-driven-rc.sp",
        "* voltage-driven RC\n\
         V1 in 0 AC 1\n\
         R1 in out 1k\n\
         C1 out 0 100n\n\
         .end\n",
    );
    let out = dir.join("pz-current.csv");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--pz-input",
        "in",
        "--pz-output",
        "out",
        "--pz-transfer",
        "current",
        "-o",
        out.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(!output.status.success(), "current input must be explicit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .contains("requested current input is parallel to an independent ideal voltage source"),
        "unexpected stderr: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pole_zero_publication_retains_angular_frequency_and_gain_units() {
    let dir = test_dir("pz-units");
    for (excitation, gain_unit, source, expected_pole) in [
        (
            "current",
            "ohm",
            "Current RC\nR1 out 0 1k\nC1 out 0 1u\n.pz out 0 out 0 cur pz\n.end\n",
            -1000.0,
        ),
        (
            "voltage",
            "dimensionless",
            "Voltage RC\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1u\n.pz in 0 out 0 vol pz\n.end\n",
            -1000.0,
        ),
        (
            "floating",
            "ohm",
            "Floating C\nR1 a 0 1k\nR2 b 0 1k\nC1 a b 1u\n.pz a 0 a 0 cur pz\n.end\n",
            -500.0,
        ),
    ] {
        let deck = write_deck(&dir, &format!("{excitation}.sp"), source);
        for format in ["json", "ascii"] {
            let out = dir.join(format!("{excitation}.{format}"));
            let output = run_rspice(&[
                "--quiet",
                "run",
                deck.to_str().unwrap(),
                "-o",
                out.to_str().unwrap(),
                "-f",
                format,
            ]);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let text = std::fs::read_to_string(&out).unwrap();
            if format == "json" {
                let document: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(document["payload"]["rootUnit"]["unit"], "radian_per_second");
                assert_eq!(document["payload"]["gainUnit"]["unit"], gain_unit);
                let pole = document["payload"]["poles"][0]["real"].as_f64().unwrap();
                assert!((pole - expected_pole).abs() < 1e-8);
                if excitation == "floating" {
                    let zero = document["payload"]["zeros"][0]["real"].as_f64().unwrap();
                    assert!((zero + 1000.0).abs() < 1e-8);
                }
            } else {
                let column = text
                    .lines()
                    .find(|line| line.split_whitespace().nth(1) == Some("pole(1)"))
                    .unwrap();
                assert_eq!(column.split_whitespace().nth(2), Some("pole"));
                if excitation == "floating" {
                    let zero = text
                        .lines()
                        .find(|line| line.split_whitespace().nth(1) == Some("zero(1)"))
                        .unwrap();
                    assert_eq!(zero.split_whitespace().nth(2), Some("zero"));
                }
                let converted = dir.join(format!("{excitation}-converted.json"));
                let output = run_rspice(&[
                    "--quiet",
                    "convert",
                    out.to_str().unwrap(),
                    converted.to_str().unwrap(),
                    "--to",
                    "json",
                ]);
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let flat: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(converted).unwrap()).unwrap();
                for signal in flat["signals"].as_array().unwrap() {
                    let name = signal["name"].as_str().unwrap();
                    let expected = if name.starts_with("pole(") || name.starts_with("zero(") {
                        "rad/s"
                    } else if matches!(name, "dc_gain" | "high_frequency_gain")
                        && gain_unit == "ohm"
                    {
                        "ohm"
                    } else {
                        "1"
                    };
                    assert_eq!(signal["unit"], expected, "{name}");
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sensitivity_exports_table() {
    let dir = test_dir("sens");
    let deck = write_deck(
        &dir,
        "div.sp",
        "* divider\n\
         V1 in 0 5\n\
         R1 in out {rtop}\n\
         R2 out 0 1k\n\
         .param rtop=1k\n\
         .op\n\
         .end\n",
    );
    let out = dir.join("sens.csv");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--sens-output",
        "out",
        "--sens-param",
        "rtop",
        "--sens-value",
        "1000",
        "-o",
        out.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let csv = std::fs::read_to_string(&out).expect("sensitivity table");
    let mut reader = csv::Reader::from_reader(common::delimited_data_text(&csv, b',').as_bytes());
    let index = reader
        .headers()
        .unwrap()
        .iter()
        .position(|name| name == "dV(out)/d(PARAM:RTOP)")
        .expect("qualified parameter derivative");
    // dV(out)/dRtop = -V*R2/(R1+R2)^2 = -1.25e-3 V/ohm
    let row = reader.records().next().unwrap().unwrap();
    let value: f64 = row[index].parse().unwrap();
    assert!(
        (value + 1.25e-3).abs() < 5e-5,
        "divider sensitivity should be ~-1.25e-3, got {value}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn netlist_dc_sensitivity_supports_branch_current_and_device_filter() {
    let dir = test_dir("sens-dc-current-filter");
    let deck = write_deck(
        &dir,
        "branch-current.sp",
        "* filtered branch-current sensitivity\n\
         V1 in 0 10\n\
         R1 in out 1k\n\
         R2 out 0 1k\n\
         .sens I(V1) R1 DC\n\
         .end\n",
    );
    let out = dir.join("sens-current.csv");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let csv = std::fs::read_to_string(&out).expect("branch-current sensitivity table");
    let mut reader = csv::Reader::from_reader(common::delimited_data_text(&csv, b',').as_bytes());
    let headers = reader.headers().unwrap();
    assert!(
        !headers.iter().any(|name| name.contains("R2")),
        "R2 must be excluded: {csv}"
    );
    let index = headers
        .iter()
        .position(|name| name == "dI(V1)/d(R1)")
        .expect("selected branch-current derivative");
    let mut rows = reader.records();
    let row = rows.next().unwrap().unwrap();
    assert!(rows.next().is_none(), "single-point DC report: {csv}");
    let derivative: f64 = row[index].parse().unwrap();
    // I(V1) = -10 / (R1 + R2), so dI(V1)/dR1 = +10/(R1+R2)^2.
    assert!(
        (derivative - 2.5e-6).abs() < 1e-10,
        "expected 2.5e-6 A/ohm, got {derivative}: {csv}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn netlist_dc_sensitivity_parameter_filter_selects_only_matching_device() {
    let dir = test_dir("sens-dc-voltage-filter");
    let deck = write_deck(
        &dir,
        "filtered-voltage.sp",
        "* filtered voltage sensitivity\n\
         V1 in 0 10\n\
         R1 in out 1k\n\
         R2 out 0 1k\n\
         .sens V(out) R2:R DC\n\
         .end\n",
    );
    let out = dir.join("sens-voltage.csv");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let csv = std::fs::read_to_string(&out).expect("filtered voltage sensitivity table");
    let mut reader = csv::Reader::from_reader(common::delimited_data_text(&csv, b',').as_bytes());
    let headers = reader.headers().unwrap();
    assert!(
        !headers.iter().any(|name| name.contains("R1")),
        "R1 must be excluded: {csv}"
    );
    let index = headers
        .iter()
        .position(|name| name == "dV(OUT)/d(R2)")
        .expect("selected parameter derivative");
    let row = reader.records().next().unwrap().unwrap();
    let derivative: f64 = row[index].parse().unwrap();
    assert!(
        (derivative - 2.5e-3).abs() < 1e-8,
        "expected dV(out)/dR2 = 2.5e-3 V/ohm, got {derivative}: {csv}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn netlist_dc_sensitivity_rejects_non_branch_current_probe() {
    let dir = test_dir("sens-dc-invalid-current");
    let deck = write_deck(
        &dir,
        "invalid-current.sp",
        "* resistor owns no DC MNA branch\n\
         V1 in 0 10\n\
         R1 in 0 1k\n\
         .sens I(R1) R1 DC\n\
         .end\n",
    );

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert!(!output.status.success(), "I(R1) must fail closed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("DC sensitivity branch-current output 'R1' was not found"),
        "unexpected error: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn netlist_dc_sensitivity_rejects_discrete_parameter_filter() {
    let dir = test_dir("sens-dc-discrete-filter");
    let deck = write_deck(
        &dir,
        "discrete-filter.sp",
        "* LEVEL is discrete and has no meaningful derivative\n\
         V1 out 0 0.6\n\
         D1 out 0 DMOD\n\
         .model DMOD D LEVEL=1 IS=1e-14\n\
         .sens V(out) DMOD:LEVEL DC\n\
         .end\n",
    );

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert!(
        !output.status.success(),
        "discrete LEVEL sensitivity must fail closed"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no DC parameter matched filter(s) DMOD:LEVEL"),
        "unexpected error: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The Spectre statistics library the mismatch decks below include, declared
/// the way a PDK declares one: two independent per-instance spreads on the
/// divider's two resistances.
const DIVIDER_STATISTICS: &str = "\
// Resistor divider mismatch.
parameters r1v=1000 r2v=2000
statistics {
 mismatch {
  vary r1v dist=gauss std=10
  vary r2v dist=gauss std=10
 }
}
";

const DIVIDER_MISMATCH_DECK: &str = "* resistor divider DC mismatch\n\
     .include \"statistics.scs\"\n\
     V1 in 0 1\n\
     R1 in out {r1v}\n\
     R2 out 0 {r2v}\n\
     .DCMATCH OUT=V(out) CONTRIBUTORS=0 SIGMA=3\n\
     .end\n";

#[test]
fn a_dcmatch_card_runs_and_publishes_its_typed_document() {
    let dir = test_dir("dcmatch");
    std::fs::write(dir.join("statistics.scs"), DIVIDER_STATISTICS)
        .expect("write the Spectre statistics library");
    let deck = write_deck(&dir, "dcmatch.sp", DIVIDER_MISMATCH_DECK);
    let out = dir.join("dcmatch.json");

    let output = run_rspice(&[
        "run",
        deck.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "-f",
        "json",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // V(out) = Vs*R2/(R1+R2), so d/dR1 = -Vs*R2/(R1+R2)^2 and
    // d/dR2 = Vs*R1/(R1+R2)^2. Algebra computed here from the deck's own
    // declared values, not a recorded number.
    let (source, r1, r2, sigma) = (1.0_f64, 1.0e3_f64, 2.0e3_f64, 10.0_f64);
    let sum = r1 + r2;
    let from_r1 = source * r2 / (sum * sum) * sigma;
    let from_r2 = source * r1 / (sum * sum) * sigma;
    let expected = (from_r1 * from_r1 + from_r2 * from_r2).sqrt();

    let document: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out).expect("mismatch document"))
            .expect("the published artifact is JSON");
    assert_eq!(document["resultKind"], "dcmatch");
    assert_eq!(document["analysis"]["tag"], "dcmatch-001");
    let sigma_total = scalar_value(&document, "sigma_total");
    let error = (sigma_total - expected).abs() / expected;
    assert!(
        error < 1.0e-3,
        "sigma_total {sigma_total} against the analytic {expected} (relative error {error})"
    );
    assert!(
        (scalar_value(&document, "nominal_value") - source * r2 / sum).abs() < 1.0e-9,
        "nominal V(out) is {}",
        scalar_value(&document, "nominal_value")
    );
    assert!(
        (scalar_value(&document, "sigma_mismatch") - sigma_total).abs() < 1.0e-12,
        "the deck declares only mismatch spread"
    );
    assert_eq!(scalar_value(&document, "sigma_process"), 0.0);
    assert!(
        (scalar_value(&document, "quoted_sigma") - 3.0 * sigma_total).abs() < 1.0e-12,
        "the card asked for 3 sigma"
    );

    // The ranked contributor table is the payload's own, and the shares of
    // the evaluated pairs account for all of the variance. A scope pairs
    // only with the variables it reads: R1 reads r1v, R2 reads r2v and V1
    // reads neither, so two scopes of one variable each make two rows.
    let contributors = document["payload"]["contributors"]
        .as_array()
        .unwrap_or_else(|| panic!("the mismatch payload carries no contributors: {document:#}"));
    let mut owners: Vec<(&str, &str)> = contributors
        .iter()
        .map(|entry| {
            (
                entry["instance"].as_str().expect("named instance"),
                entry["parameter"].as_str().expect("named parameter"),
            )
        })
        .collect();
    owners.sort_unstable();
    assert_eq!(owners, [("R1", "R1V"), ("R2", "R2V")], "{document:#}");
    let shares: f64 = contributors
        .iter()
        .map(|entry| entry["share"].as_f64().expect("numeric share"))
        .sum();
    assert!((shares - 1.0).abs() < 1.0e-9, "shares sum to {shares}");

    // The terminal summary quotes what the document publishes, under the
    // same names.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("DC mismatch information:") && stdout.contains("sigma_total ="),
        "unexpected summary: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dcmatch_control_routes_publish_the_direct_report_and_presentations() {
    let dir = test_dir("dcmatch-control");
    std::fs::write(dir.join("statistics.scs"), DIVIDER_STATISTICS).unwrap();
    let analysis = "DCMATCH OUT=V(out) CONTRIBUTORS=0 SIGMA=3";
    let presentation = "print sigma_total quoted_sigma contribution share";
    let mut documents = Vec::new();
    for (route, commands) in [
        ("direct", format!(".{analysis}")),
        (
            "explicit",
            format!(".control\n{analysis}\n{presentation}\n.endc"),
        ),
        (
            "run",
            format!(".{analysis}\n.control\nrun\n{presentation}\n.endc"),
        ),
    ] {
        let source = DIVIDER_MISMATCH_DECK.replace(&format!(".{analysis}"), &commands);
        let deck = write_deck(&dir, &format!("{route}.sp"), &source);
        let checked = run_rspice(&["--quiet", "check", deck.to_str().unwrap(), "--json"]);
        assert!(checked.status.success(), "{route}: {checked:?}");
        let output = dir.join(format!("{route}.json"));
        let run = run_rspice(&[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
            "-f",
            "json",
        ]);
        assert!(run.status.success(), "{route}: {run:?}");
        let path = if route == "direct" {
            output
        } else {
            dir.join(format!("{route}.dcmatch-001.json"))
        };
        let text = std::fs::read_to_string(path).unwrap();
        rspice_core::execution::AnalysisResultDocument::from_json(&text).unwrap();
        let document: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(document["resultKind"], "dcmatch");
        documents.push(document);
        if route != "direct" {
            let print: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.join(format!("{route}.control-001.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(print["scalars"].as_array().unwrap().len(), 2);
            assert_eq!(print["traces"][0]["y"]["unit"], "V");
            // One contribution per contributor: R1 with r1v and R2 with r2v,
            // the only scopes that read a declared variable.
            assert_eq!(
                print["traces"][0]["y"]["samples"].as_array().unwrap().len(),
                2
            );
        }
    }
    for document in &documents[1..] {
        assert_eq!(document["payload"], documents[0]["payload"]);
        assert_eq!(document["scalars"], documents[0]["scalars"]);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_dcmatch_card_without_statistics_reports_the_engines_remedy() {
    let dir = test_dir("dcmatch-no-statistics");
    let deck = write_deck(
        &dir,
        "no-statistics.sp",
        "* the same divider with no statistics block bound to it\n\
         V1 in 0 1\n\
         R1 in out 1k\n\
         R2 out 0 2k\n\
         .DCMATCH OUT=V(out)\n\
         .end\n",
    );

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert!(
        !output.status.success(),
        "a mismatch card with no declared spread must fail closed"
    );
    // The engine's own refusal text, unchanged: there is no default spread,
    // and the remedy names the block the deck has to declare.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("statistics { mismatch { vary ... } }"),
        "unexpected error: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn authored_monte_carlo_confidence_survives_cli_export() {
    let dir = test_dir("mc_confidence");
    let deck = write_deck(
        &dir,
        "confidence.sp",
        "MC confidence\n.param rload=1k\nV1 in 0 1\nR1 in out {rload}\nR2 out 0 1k\n.mc 8 SEED 7 UNIFORM 0.1 CONFIDENCE 90 CI BOOTSTRAP RESAMPLES 257 BOOTSEED 18446744073709551615\n.end\n",
    );
    let output_path = dir.join("confidence.json");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        output_path.to_str().unwrap(),
        "-f",
        "json",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output_path).unwrap()).unwrap();
    assert_eq!(scalar_value(&result, "mean_confidence_level_pct"), 90.0);
    assert_eq!(
        scalar_value(&result, "mean_confidence_bootstrap_resamples"),
        257.0
    );
    let scalar = |name: &str| {
        result["scalars"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .unwrap()["value"]["value"]
            .clone()
    };
    assert_eq!(
        scalar("mean_confidence_method"),
        "percentile-bootstrap-mean-v1"
    );
    assert_eq!(
        scalar("mean_confidence_bootstrap_seed").as_u64(),
        Some(u64::MAX)
    );
}

#[test]
fn monte_carlo_ranges_export_original_trial_indices() {
    let dir = test_dir("mc_range");
    let deck = write_deck(
        &dir,
        "range.sp",
        "MC range\n.param X=1\nV1 out 0 {X}\nR1 out 0 1k\n.mc 3 START=37 SEED 42 DIST GAUSS SPREAD 0.1\n.end\n",
    );
    for format in ["json", "csv"] {
        let path = dir.join(format!("range.{format}"));
        let output = run_rspice(&[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            path.to_str().unwrap(),
            "-f",
            format,
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = std::fs::read_to_string(path).unwrap();
        if format == "json" {
            let document: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                document["payload"]["successfulTrialIndices"],
                serde_json::json!([37, 38, 39])
            );
            assert_eq!(scalar_value(&document, "first_trial"), 37.0);
        } else {
            assert!(text.contains("trial_index"), "{text}");
            let indices = text
                .lines()
                .filter_map(|line| line.split(',').next()?.trim().parse::<f64>().ok())
                .collect::<Vec<_>>();
            assert_eq!(indices, [37.0, 38.0, 39.0], "{text}");
        }
    }
}
