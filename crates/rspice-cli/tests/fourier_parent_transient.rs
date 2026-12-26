//! `.FOUR` is a post-process of an authored transient, never an independently
//! invented simulation.

mod common;

use common::{fixture, read_json, test_dir};

use serde_json::Value;
use std::process::Command;

/// Real samples of one named series in a typed result document.
fn samples(document: &Value, name: &str) -> Vec<f64> {
    document["signals"]
        .as_array()
        .expect("signals array")
        .iter()
        .find(|signal| signal["descriptor"]["canonicalName"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("missing series '{name}' in {document:#}"))["values"]["samples"]
        .as_array()
        .expect("real samples")
        .iter()
        .map(|sample| sample.as_f64().expect("finite sample"))
        .collect()
}

/// The magnitude the document publishes for one harmonic index.
///
/// The harmonic index is the document's own axis, so the row is selected by
/// the coordinate rather than by position.
fn harmonic_magnitude(document: &Value, harmonic: i64) -> f64 {
    let index = document["axes"]
        .as_array()
        .expect("document axes")
        .iter()
        .find(|axis| axis["name"].as_str() == Some("harmonic"))
        .expect("harmonic axis")["values"]["values"]
        .as_array()
        .expect("harmonic coordinates")
        .iter()
        .position(|value| value.as_i64() == Some(harmonic))
        .unwrap_or_else(|| panic!("harmonic {harmonic} is not on the axis of {document:#}"));
    samples(document, "harmonic_magnitude")[index]
}

#[test]
fn fourier_consumes_the_authored_transient_and_exports_currents_with_parent_identity() {
    let directory = test_dir("attached");
    let requested = directory.join("results.json");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "run",
            fixture("four_attached_tran.cir")
                .to_str()
                .expect("UTF-8 fixture path"),
            "--output",
            requested.to_str().expect("UTF-8 output path"),
            "--format",
            "json",
        ])
        .output()
        .expect("run attached Fourier fixture");
    assert!(
        output.status.success(),
        "attached Fourier run failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The core evaluates one spectrum per resolved `.FOUR` operand and the
    // shared result document names one spectrum, so each operand is its own
    // analysis instance with its own artifact.
    let voltage_path = directory.join("results.four-001.json");
    let current_path = directory.join("results.four-002.json");
    let transient_path = directory.join("results.tran-001.json");
    assert!(
        transient_path.exists(),
        "authored transient artifact is missing"
    );
    assert!(voltage_path.exists(), "voltage Fourier artifact is missing");
    assert!(current_path.exists(), "current Fourier artifact is missing");
    assert!(
        !requested.exists(),
        "multi-analysis base path was overwritten"
    );

    let voltage = read_json(&voltage_path);
    let current = read_json(&current_path);
    for (document, tag) in [(&voltage, "four-001"), (&current, "four-002")] {
        assert_eq!(document["resultKind"], "fourier");
        assert_eq!(document["analysis"]["tag"], tag);
        assert_eq!(
            document["parentAnalysis"]["tag"], "tran-001",
            "a Fourier spectrum must name the transient it post-processed"
        );
    }
    assert_eq!(voltage["payload"]["output"], "V(IN,MID)");
    assert_eq!(current["payload"]["output"], "I(V1)");
    assert_eq!(voltage["signals"][0]["descriptor"]["unit"]["unit"], "volt");
    assert_eq!(
        current["signals"][0]["descriptor"]["unit"]["unit"],
        "ampere"
    );
    let differential = harmonic_magnitude(&voltage, 1);
    let source_current = harmonic_magnitude(&current, 1);
    assert!(
        (differential - 0.5).abs() <= 5.0e-3,
        "V(in,mid) fundamental is {differential}, expected 0.5"
    );
    assert!(
        (source_current - 5.0e-4).abs() <= 5.0e-6,
        "I(V1) fundamental is {source_current}, expected 0.5 mA"
    );
}

#[test]
fn fourier_without_an_authored_transient_fails_without_an_artifact() {
    let directory = test_dir("missing_tran");
    let deck = directory.join("missing_tran.cir");
    let requested = directory.join("fourier.json");
    std::fs::write(
        &deck,
        "* missing parent transient\nV1 out 0 1\nR1 out 0 1k\n.FOUR 1k V(out) I(V1)\n.END\n",
    )
    .expect("write missing-parent deck");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "run",
            deck.to_str().expect("UTF-8 deck path"),
            "--output",
            requested.to_str().expect("UTF-8 output path"),
            "--format",
            "json",
        ])
        .output()
        .expect("run missing-parent Fourier fixture");
    assert!(
        !output.status.success(),
        "missing parent transient was accepted"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("requires a completed authored .TRAN"),
        "missing-parent diagnostic was not explicit: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !requested.exists(),
        "failed Fourier request published an artifact"
    );
}

/// A deck with two transients gets its `.FOUR` identities and its parent
/// bindings from the canonical plan, not from the order the CLI happened to
/// publish spectra in: the second card post-processes the second transient.
#[test]
fn each_fourier_card_is_named_and_parented_by_the_canonical_plan() {
    let directory = test_dir("two_parents");
    let deck = directory.join("two_parents.cir");
    let requested = directory.join("results.json");
    std::fs::write(
        &deck,
        "* one .FOUR card per authored transient\n\
         V1 in 0 SIN(0 1 1k)\n\
         R1 in mid 1k\n\
         R2 mid 0 1k\n\
         .TRAN 2u 4m\n\
         .FOUR 1k V(in,mid)\n\
         .TRAN 2u 4m\n\
         .FOUR 1k I(V1)\n\
         .END\n",
    )
    .expect("write two-transient deck");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "run",
            deck.to_str().expect("UTF-8 deck path"),
            "--output",
            requested.to_str().expect("UTF-8 output path"),
            "--format",
            "json",
        ])
        .output()
        .expect("run two-transient Fourier deck");
    assert!(
        output.status.success(),
        "two-transient Fourier run failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let first = read_json(&directory.join("results.four-001.json"));
    let second = read_json(&directory.join("results.four-002.json"));
    assert_eq!(first["payload"]["output"], "V(IN,MID)");
    assert_eq!(first["parentAnalysis"]["tag"], "tran-001");
    assert_eq!(second["payload"]["output"], "I(V1)");
    assert_eq!(
        second["parentAnalysis"]["tag"], "tran-002",
        "the second .FOUR card post-processes the second authored transient"
    );
}

/// Integrate the inverter's exported linear segments over the last 50 ns.
/// Simpson quadrature is independent of the engine's exact Fourier integral.
fn inverter_thd(path: &std::path::Path) -> f64 {
    let (headers, rows) = common::read_numeric_csv(path);
    assert_eq!(&headers[..2], ["time", "V(2)"]);
    let power = |harmonic: i32| {
        let omega = std::f64::consts::TAU * f64::from(harmonic);
        let (mut re, mut im) = (0., 0.);
        for [left, right] in rows.array_windows() {
            let (a, b) = (left[0].unwrap() / 50e-9, right[0].unwrap() / 50e-9);
            let (u, v) = (left[1].unwrap(), right[1].unwrap());
            let start = a.max(1.);
            if b <= start {
                continue;
            }
            let dt = (b - start) / 32.;
            for i in 0..=32 {
                let t = start + f64::from(i) * dt;
                let y = u + (v - u) * ((t - a) / (b - a));
                let weight = match i {
                    0 | 32 => 1.,
                    _ if i % 2 == 0 => 2.,
                    _ => 4.,
                };
                let (sin, cos) = (omega * t).sin_cos();
                re += weight * dt * y * cos;
                im += weight * dt * y * sin;
            }
        }
        // Common quadrature and amplitude factors cancel in the ratio.
        re * re + im * im
    };
    100. * ((2..=9).map(power).sum::<f64>() / power(1)).sqrt()
}

/// Each dialect reads `.FOUR` by its own simulator's rule, and none refuses
/// steps that are coarse next to the ninth harmonic (1 ns against its 5.6 ns
/// period). On this inverter the oracles print THD 33.2195 % (Xyce 7.10: a
/// natural spline through the last period's steps onto 200 points, then a
/// DFT), 32.8192 % (ngspice 46: linear interpolation onto 200 points, then a
/// DFT) and 33.2106 % (QSPICE: the Fourier integral of the piecewise-linear
/// waveform, which on LTspice's own waveform gives LTspice's nine-harmonic
/// 33.1254 %). Each rule applied to its oracle's own waveform reproduces that
/// oracle. The native controller uses QSPICE's TSTOP/1024 ceiling and
/// reads 33.2148 %. With an explicit 1 ns TMAX the same rule on the
/// coarser grid gives 33.0788 %.
#[test]
fn each_dialect_reads_a_coarse_four_window_by_its_own_simulator_s_rule() {
    let directory = test_dir("four_dialects");
    let deck = directory.join("inverter.cir");
    std::fs::write(
        &deck,
        "* CMOS INVERTER\nM1 2 1 0 0 NMOS W = 20U L = 5U\nM2 2 1 3 3 PMOS W = 40U L = 5U\n\
         VDD 3 0 5\nVIN 1 0 SIN 2.5 2.5 20MEG\n\
         .MODEL NMOS NMOS LEVEL = 3 CGDO = .2N CGSO = .2N CGBO = 2N\n\
         .MODEL PMOS PMOS LEVEL = 3 CGDO = .2N CGSO = .2N CGBO = 2N\n\
         .TRAN 1N 100N\n.PRINT TRAN V(2) V(1)\n.FOUR 20MEG V(2)\n.END\n",
    )
    .expect("write the inverter deck");
    let coarse = directory.join("coarse.cir");
    std::fs::write(
        &coarse,
        std::fs::read_to_string(&deck)
            .expect("read the inverter deck")
            .replace(".TRAN 1N 100N", ".TRAN 1N 100N 0 1N"),
    )
    .expect("write the coarse inverter deck");
    // Each THD reference uses the accepted grid of its own solver.
    for (dialect, solver, deck, expected) in [
        ("best", "rspice", &deck, 33.2148),
        ("best", "rspice", &coarse, 33.0788),
        ("ngspice", "ngspice", &deck, 32.8118),
        ("xyce", "xyce", &deck, 33.2192),
    ] {
        let stem = deck
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("a stem");
        let dialect_stem = format!("{dialect}-{stem}");
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "run", "--spice-dialect", dialect])
            .args(["--solver-policy", solver])
            .arg(deck)
            .arg("--output")
            .arg(directory.join(format!("{dialect_stem}.csv")))
            .args(["--format", "csv"])
            .output()
            .expect("run the inverter deck");
        assert!(
            output.status.success(),
            "{dialect}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let table = std::fs::read_to_string(directory.join(format!("{dialect_stem}.four-001.csv")))
            .expect("the Fourier table");
        let row = table
            .lines()
            .find(|line| !line.starts_with('#') && !line.starts_with("parent_analysis_id"))
            .expect("a harmonic row");
        let thd = row
            .rsplit(',')
            .next()
            .and_then(|value| value.parse::<f64>().ok())
            .expect("a THD column");
        assert!(
            (thd - expected).abs() < 2e-3,
            "{dialect_stem}: THD {thd} %, expected {expected} %"
        );
        if solver == "rspice" {
            let path = directory.join(format!("{dialect_stem}.tran-001.csv"));
            let integrated = inverter_thd(&path);
            assert!(
                (thd - integrated).abs() < 1e-6,
                "{dialect_stem}: THD {thd} %, integrated waveform {integrated} %"
            );
        }
    }
}
