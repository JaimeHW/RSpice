//! Integration tests for `.MEAS` result display: the stdout summary
//! must keep SPICE-scale magnitudes visible (a ~220ns risetime used to render
//! as `0.000000`), and the `--meas-file` writers must keep full precision.

mod common;

use common::{csv_column, run_rspice, test_dir};

/// RC low-pass with tau = 100ns: risetime (10%..90% of a 5V step) is
/// ln(9)*tau ~= 219.7ns, far below fixed-point display resolution.
const SUB_MICROSECOND_DECK: &str = "* RC low-pass\n\
     V1 in 0 PULSE(0 5 0 1n 1n 1u 2u)\n\
     R1 in out 1k\n\
     C1 out 0 100p\n\
     .TRAN 1n 2u\n\
     .MEAS TRAN risetime TRIG V(out) VAL=0.5 RISE=1 TARG V(out) VAL=4.5 RISE=1\n\
     .END\n";

const EXPECTED_RISETIME: f64 = 2.197e-7;

#[test]
fn meas_summary_displays_sub_microsecond_values() {
    let dir = test_dir("stdout");
    let deck = dir.join("rc.sp");
    std::fs::write(&deck, SUB_MICROSECOND_DECK).expect("write deck");

    let output = run_rspice(&["run", deck.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);

    let line = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("RISETIME ="))
        .unwrap_or_else(|| panic!("no RISETIME line in output:\n{stdout}"));
    assert!(
        !line.contains("0.000000"),
        "sub-microsecond risetime must not display as zero: {line}"
    );

    let value: f64 = line
        .split('=')
        .nth(1)
        .expect("value field")
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("unparseable value in '{line}': {e}"));
    assert!(
        (value - EXPECTED_RISETIME).abs() < 5e-9,
        "displayed risetime should be ~219.7ns, got {value}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Transient measurements can address the time axis (`FIND TIME WHEN`) and
/// branch currents (`I(v1)`), and DC measurements evaluate against the sweep.
#[test]
fn time_current_and_dc_measurements_evaluate() {
    let dir = test_dir("signals");
    let deck = dir.join("rc_signals.sp");
    // tau = 100ns; V(out) crosses 2.5V (half of 5V) at ln(2)*tau ~= 69.3ns.
    std::fs::write(
        &deck,
        "* RC low-pass, time and current measurements\n\
         V1 in 0 PULSE(0 5 0 1n 1n 1u 2u)\n\
         R1 in out 1k\n\
         C1 out 0 100p\n\
         .TRAN 1n 2u\n\
         .MEAS TRAN tcross FIND TIME WHEN V(out)=2.5\n\
         .MEAS TRAN ipeak MIN I(v1)\n\
         .END\n",
    )
    .expect("write deck");

    let output = run_rspice(&["run", deck.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);

    let tcross_line = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("TCROSS ="))
        .unwrap_or_else(|| panic!("no TCROSS line in output:\n{stdout}"));
    assert!(
        !tcross_line.contains("FAILED"),
        "TIME-based measurement must evaluate: {tcross_line}"
    );
    let tcross: f64 = tcross_line
        .split('=')
        .nth(1)
        .expect("value field")
        .trim()
        .parse()
        .expect("numeric tcross");
    assert!(
        (tcross - 6.93e-8).abs() < 2e-9,
        "half-rail crossing should be ~ln(2)*tau = 69.3ns, got {tcross}"
    );

    // Charging current peaks at -5V/1k = -5mA (out of the source).
    let ipeak_line = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("IPEAK ="))
        .unwrap_or_else(|| panic!("no IPEAK line in output:\n{stdout}"));
    assert!(
        !ipeak_line.contains("FAILED"),
        "current-based measurement must evaluate: {ipeak_line}"
    );
    let ipeak: f64 = ipeak_line
        .split('=')
        .nth(1)
        .expect("value field")
        .trim()
        .parse()
        .expect("numeric ipeak");
    assert!(
        (ipeak + 5e-3).abs() < 5e-4,
        "peak charging current should be ~-5mA, got {ipeak}"
    );

    // DC sweep measurement: divider halves the swept source.
    let dc_deck = dir.join("divider.sp");
    std::fs::write(
        &dc_deck,
        "* divider\n\
         V1 in 0 5\n\
         R1 in out 1k\n\
         R2 out 0 1k\n\
         .DC V1 0 5 0.5\n\
         .MEAS DC vhalf FIND V(out) AT=2.5\n\
         .END\n",
    )
    .expect("write dc deck");
    let output = run_rspice(&["run", dc_deck.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "dc run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let vhalf_line = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("VHALF ="))
        .unwrap_or_else(|| panic!("no VHALF line in output:\n{stdout}"));
    let vhalf: f64 = vhalf_line
        .split('=')
        .nth(1)
        .expect("value field")
        .trim()
        .parse()
        .expect("numeric vhalf");
    assert!(
        (vhalf - 1.25).abs() < 1e-6,
        "V(out) at V1=2.5 through the divider should be 1.25V, got {vhalf}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// AC measurements evaluate against the derived real series: magnitude,
/// decibels, and phase in degrees, with the frequency axis addressable.
#[test]
fn ac_measurements_evaluate() {
    let dir = test_dir("ac");
    let deck = dir.join("rc_ac.sp");
    // -3dB corner of the RC low-pass: 1/(2*pi*1k*100n) = 1591.55 Hz,
    // where the phase is exactly -45 degrees.
    std::fs::write(
        &deck,
        "* RC low-pass AC\n\
         V1 in 0 AC 1\n\
         R1 in out 1k\n\
         C1 out 0 100n\n\
         .AC DEC 50 10 1Meg\n\
         .MEAS AC f3db FIND FREQUENCY WHEN VDB(out)=-3.0103\n\
         .MEAS AC corner_phase FIND VP(out) WHEN VDB(out)=-3.0103\n\
         .END\n",
    )
    .expect("write deck");

    let output = run_rspice(&["run", deck.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);

    let value_of = |name: &str| -> f64 {
        let line = stdout
            .lines()
            .find(|line| line.trim_start().starts_with(name))
            .unwrap_or_else(|| panic!("no {name} line in output:\n{stdout}"));
        assert!(!line.contains("FAILED"), "{name} must evaluate: {line}");
        line.split('=')
            .nth(1)
            .expect("value")
            .trim()
            .parse()
            .expect("numeric")
    };

    let f3db = value_of("F3DB =");
    assert!(
        (f3db - 1591.55).abs() < 25.0,
        "-3dB corner should be ~1591.55 Hz, got {f3db}"
    );
    let phase = value_of("CORNER_PHASE =");
    assert!(
        (phase + 45.0).abs() < 1.0,
        "phase at the corner should be ~-45 degrees, got {phase}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// NOISE measurements address the spectral densities; GOAL/TOL turns a
/// measurement into a pass-fail check that gates the exit code.
#[test]
fn noise_measurements_and_goal_checks() {
    let dir = test_dir("noise_goal");
    let deck = dir.join("rc_noise.sp");
    // 1k resistor at 300.15K: ONOISE exposes the one-sided power spectral
    // density, 4kTR = 1.6576e-17 V^2/Hz, flat well below the 1591 Hz corner.
    std::fs::write(
        &deck,
        "* RC noise\n\
         V1 in 0 AC 1\n\
         R1 in out 1k\n\
         C1 out 0 100n\n\
         .NOISE V(out) V1 DEC 20 10 100k\n\
         .MEAS NOISE spot FIND ONOISE AT=10 GOAL=1.657e-17 TOL=1e-20\n\
         .END\n",
    )
    .expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "in-tolerance GOAL must pass: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The same measurement with an impossible goal gates the exit code.
    let bad = dir.join("rc_noise_bad.sp");
    std::fs::write(
        &bad,
        "* RC noise, wrong goal\n\
         V1 in 0 AC 1\n\
         R1 in out 1k\n\
         C1 out 0 100n\n\
         .NOISE V(out) V1 DEC 20 10 100k\n\
         .MEAS NOISE spot FIND ONOISE AT=10 GOAL=8.1e-17 TOL=1e-20\n\
         .END\n",
    )
    .expect("write deck");
    let output = run_rspice(&["--quiet", "run", bad.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "missed GOAL must exit 3: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("SPOT"),
        "failure names the measurement: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn meas_file_writers_keep_full_precision() {
    let dir = test_dir("files");
    let deck = dir.join("rc.sp");
    std::fs::write(&deck, SUB_MICROSECOND_DECK).expect("write deck");

    // JSON (default --meas-file format) carries the raw f64
    let json_path = dir.join("meas.json");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--meas-file",
        json_path.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "json run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&json_path).expect("read json"))
            .expect("parse meas json");
    let value = json["measurements"][0]["value"]
        .as_f64()
        .expect("numeric measurement value");
    assert!(
        (value - EXPECTED_RISETIME).abs() < 5e-9,
        "JSON risetime should be ~219.7ns, got {value}"
    );

    // CSV uses scientific notation, so the magnitude survives round-trip
    let csv_path = dir.join("meas.csv");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--meas-file",
        csv_path.to_str().unwrap(),
        "--meas-format",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "csv run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let csv = std::fs::read_to_string(&csv_path).expect("read csv");
    let row = csv
        .lines()
        .find(|line| line.to_ascii_uppercase().contains("RISETIME"))
        .unwrap_or_else(|| panic!("no RISETIME row in csv:\n{csv}"));
    let value: f64 = row
        .split(',')
        .nth(2)
        .expect("value column")
        .parse()
        .unwrap_or_else(|e| panic!("unparseable value in '{row}': {e}"));
    assert!(
        (value - EXPECTED_RISETIME).abs() < 5e-9,
        "CSV risetime should be ~219.7ns, got {value}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn xyce_continuous_failvalue_is_reachable_through_the_cli() {
    let dir = test_dir("continuous_failvalue");
    let deck = dir.join("continuous.sp");
    let json_path = dir.join("continuous.json");
    let summary_path = dir.join("summary.json");
    std::fs::write(
        &deck,
        "* Xyce continuous measurement\n\
         V1 out 0 PWL(0 -1 1 1 2 -1)\n\
         R1 out 0 1k\n\
         .TRAN 0.1 2\n\
         .MEASURE TRAN peak MAX V(out)\n\
         .MEASURE TRAN_CONT crossings WHEN V(out)=0 CROSS=1 FAILVALUE=1\n\
         .END\n",
    )
    .expect("write continuous deck");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--spice-dialect",
        "xyce",
        "--meas-file",
        json_path.to_str().unwrap(),
        "--summary",
        summary_path.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "the second record must fail FAILVALUE: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&json_path).expect("read JSON report"))
            .expect("parse JSON report");
    let all = json["measurements"]
        .as_array()
        .expect("mixed scalar and continuous measurement rows");
    assert_eq!(all.len(), 3);
    assert_eq!(all[0]["name"], "PEAK");
    assert_eq!(all[0]["unit"], "V");
    assert_eq!(all[0]["classification"], "measured");
    let rows = &all[1..];
    for (i, verdict) in ["verified", "failed"].into_iter().enumerate() {
        assert_eq!(rows[i]["name"], "CROSSINGS");
        assert_eq!(rows[i]["unit"], "s");
        assert_eq!(rows[i]["source"]["occurrence"], i + 1);
        assert_eq!(rows[i]["classification"], verdict);
    }
    assert_eq!(rows.len(), 2, "every crossing must remain a distinct row");
    assert_eq!(rows[0]["record_index"], 0);
    assert_eq!(rows[0]["event_axis"], 0.5);
    assert_eq!(rows[0]["raw_value"], 0.5);
    assert_eq!(rows[0]["failure_limit"], 1.0);
    assert_eq!(rows[0]["passed"], true);
    assert_eq!(rows[1]["record_index"], 1);
    assert_eq!(rows[1]["event_axis"], 1.5);
    assert_eq!(rows[1]["raw_value"], 1.5);
    assert_eq!(rows[1]["failure_limit_exceeded"], true);
    assert_eq!(rows[1]["passed"], false);
    assert_eq!(rows[1]["aggregate_policy"], "all_records_must_pass");

    let expected_summary_rows: Vec<_> = all
        .iter()
        .map(|row| {
            let mut row = row.as_object().expect("measurement object").clone();
            row.remove("run");
            row.remove("netlist");
            serde_json::Value::Object(row)
        })
        .collect();
    let summary: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&summary_path).expect("read summary"))
            .expect("parse summary");
    assert_eq!(summary["passed"], false);
    for counts in [&summary["counts"], &json] {
        assert_eq!(counts["measured"], 1);
        assert_eq!(counts["verified"], 1);
    }
    assert_eq!(summary["counts"]["failed_measurements"], 1);
    assert_eq!(
        summary["runs"][0]["measurements"],
        serde_json::json!(expected_summary_rows),
        "the summary must retain every measurement field from the dedicated report"
    );

    let allowed = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--spice-dialect",
        "xyce",
        "--allow-failed-meas",
        "--summary",
        "-",
    ]);
    assert_eq!(allowed.status.code(), Some(0));
    let allowed_summary: serde_json::Value =
        serde_json::from_slice(&allowed.stdout).expect("parse stdout summary");
    assert_eq!(allowed_summary["passed"], true);
    assert_eq!(allowed_summary["runs"][0]["passed"], false);
    assert_eq!(allowed_summary["counts"]["failed_measurements"], 1);
    assert_eq!(
        allowed_summary["runs"][0]["measurements"],
        serde_json::json!(expected_summary_rows),
        "allowing failed measurements must preserve the full record and its verdict"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `WHEN v(a)=v(b)` and `TRIG v(a)=v(b)` count edges by the slope of
/// v(a) - v(b) in every dialect. v(a) rises throughout, v(a) - v(b) falls
/// through zero at 0.5 and 2.5 and rises through it at 1.5 and 3.5, and v(d)
/// crosses the constant v(c) at 0.5 and 1.5. ngspice-46 and LTspice 26.1.1
/// print every value below for this deck (ngspice refuses the two-signal
/// TRIG, so `D1` is LTspice's alone). Xyce 7.10, counting the left
/// operand's slope, gives R1 0.5 and R2 1.5 and fails the falls, the
/// constant-left measures and D1.
#[test]
fn two_signal_conditions_count_edges_by_their_difference_in_every_dialect() {
    let dir = test_dir("two_signal_conditions");
    let deck = dir.join("when.cir");
    std::fs::write(
        &deck,
        "* two-signal WHEN and TRIG\n\
         Va a 0 PWL(0 0 4 4)\n\
         Vb b 0 PWL(0 -1 1 2 2 1 3 4 4 3)\n\
         Vc c 0 1\n\
         Vd d 0 PWL(0 0 1 2 2 0)\n\
         Ra a 0 1k\n\
         Rb b 0 1k\n\
         Rc c 0 1k\n\
         Rd d 0 1k\n\
         .tran 1m 4 0 1m\n\
         .meas tran r1 when v(a)=v(b) rise=1\n\
         .meas tran r2 when v(a)=v(b) rise=2\n\
         .meas tran f1 when v(a)=v(b) fall=1\n\
         .meas tran f2 when v(a)=v(b) fall=2\n\
         .meas tran c3 when v(a)=v(b) cross=3\n\
         .meas tran rl when v(a)=v(b) rise=last\n\
         .meas tran fl when v(a)=v(b) fall=last\n\
         .meas tran x1 when v(c)=v(d)\n\
         .meas tran kr when v(c)=v(d) rise=1\n\
         .meas tran kf when v(c)=v(d) fall=1\n\
         .meas tran d1 trig v(a)=v(b) rise=1 targ v(a)=v(b) fall=2\n\
         .end\n",
    )
    .expect("write two-signal deck");

    let expected = [
        ("R1", 1.5),
        ("R2", 3.5),
        ("F1", 0.5),
        ("F2", 2.5),
        ("C3", 2.5),
        ("RL", 3.5),
        ("FL", 2.5),
        ("X1", 0.5),
        ("KR", 1.5),
        ("KF", 0.5),
        ("D1", 1.0),
    ];
    for dialect in ["best", "ngspice", "xyce"] {
        let output = run_rspice(&["run", deck.to_str().unwrap(), "--spice-dialect", dialect]);
        assert!(
            output.status.success(),
            "{dialect} run failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        for (name, value) in expected {
            if dialect == "ngspice" && name == "D1" {
                continue;
            }
            let prefix = format!("{name} =");
            let line = stdout
                .lines()
                .find(|line| line.trim_start().starts_with(&prefix))
                .unwrap_or_else(|| panic!("{dialect}: no {name} line in output:\n{stdout}"));
            let actual: f64 = line
                .split('=')
                .nth(1)
                .and_then(|field| field.trim().parse().ok())
                .unwrap_or_else(|| panic!("{dialect}: unparseable {name} line '{line}'"));
            assert!(
                (actual - value).abs() < 1e-6,
                "{dialect}: {name} = {actual}, expected {value}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Run `deck` in `dialect` and return its CSV export.
fn print_run(tag: &str, dialect: &str, deck: &str) -> Result<String, String> {
    let dir = test_dir(tag);
    let path = dir.join("deck.cir");
    let csv = dir.join("out.csv");
    std::fs::write(&path, deck).expect("write deck");
    let output = run_rspice(&[
        "run",
        path.to_str().unwrap(),
        "--spice-dialect",
        dialect,
        "-o",
        csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    let result = if output.status.success() {
        Ok(std::fs::read_to_string(&csv).expect("read CSV"))
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    };
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn assert_rows(name: &str, actual: &[f64], expected: impl IntoIterator<Item = f64>) {
    let expected = expected.into_iter().collect::<Vec<_>>();
    assert_eq!(actual.len(), expected.len(), "{name}: row count");
    for (row, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
        assert!(
            (actual - expected).abs() <= 1e-12 * expected.abs().max(1.0),
            "{name} row {row}: {actual}, expected {expected}"
        );
    }
}

/// A measure named on a Xyce `.PRINT` card prints its value as it stands at
/// each row, after taking in that row's point, in every analysis: Xyce 7.10
/// prints `.MEASURE AC MX MAX VR(2)` of this RC as 7.16956800e-01, the first
/// point's VR(2), on all nine rows. Other dialects have no such operand.
#[test]
fn xyce_prints_a_measure_by_name_as_its_running_value() {
    let rc = "V1 1 0 DC 0 AC 1 SIN(0 1 1k)\nR1 1 2 1k\nC1 2 0 1u\n";
    let tran = print_run(
        "print_measure_tran",
        "xyce",
        &format!(
            "* running max\n{rc}.tran 0 1m\n.print tran v(2) mx {{2*mx}}\n\
             .measure tran mx max v(2)\n.end\n"
        ),
    )
    .expect("TRAN run");
    let voltage = csv_column(&tran, "v(2)");
    let running_max = voltage
        .iter()
        .scan(f64::NEG_INFINITY, |max, value| {
            *max = max.max(*value);
            Some(*max)
        })
        .collect::<Vec<_>>();
    assert!(voltage.len() > 10 && running_max.last() > voltage.last());
    assert_rows("TRAN mx", &csv_column(&tran, "mx"), running_max.clone());
    assert_rows(
        "TRAN {2*mx}",
        &csv_column(&tran, "{2*mx}"),
        running_max.iter().map(|value| 2.0 * value),
    );

    let ac = print_run(
        "print_measure_ac",
        "xyce",
        &format!(
            "* running extrema\n{rc}.ac dec 2 100 1meg\n.print ac vr(2) mx mn pp\n\
             .measure ac mx max vr(2)\n.measure ac mn min vr(2)\n.measure ac pp pp vr(2)\n.end\n"
        ),
    )
    .expect("AC run");
    let real = csv_column(&ac, "vr(2)");
    let first = 1.0 / (1.0 + (2.0 * std::f64::consts::PI * 100.0 * 1e-3_f64).powi(2));
    assert!(
        (real[0] - first).abs() < 1e-12,
        "VR(2) at 100 Hz: {}",
        real[0]
    );
    assert_rows("AC mx", &csv_column(&ac, "mx"), real.iter().map(|_| first));
    assert_rows("AC mn", &csv_column(&ac, "mn"), real.clone());
    assert_rows(
        "AC pp",
        &csv_column(&ac, "pp"),
        real.iter().map(|value| first - value),
    );

    let noise = print_run(
        "print_measure_noise",
        "xyce",
        &format!(
            "* running min\n{rc}.noise v(2) V1 dec 2 100 1meg\n.print noise vr(2) mn\n\
             .measure noise mn min vr(2)\n.end\n"
        ),
    )
    .expect("NOISE run");
    assert_rows(
        "NOISE mn",
        &csv_column(&noise, "mn"),
        csv_column(&noise, "vr(2)"),
    );

    let divider = "V1 1 0 DC 0\nR1 1 2 1k\nR2 2 0 1k\n.dc V1 0 1 0.25\n.print dc v(2) mx mn\n\
                   .measure dc mx max v(2)\n.measure dc mn min v(2)\n.end\n";
    let dc =
        print_run("print_measure_dc", "xyce", &format!("* divider\n{divider}")).expect("DC run");
    assert_rows(
        "DC mx",
        &csv_column(&dc, "mx"),
        [0.0, 0.125, 0.25, 0.375, 0.5],
    );
    assert_rows("DC mn", &csv_column(&dc, "mn"), [0.0; 5]);

    let refused = print_run(
        "print_measure_ngspice",
        "ngspice",
        &format!("* divider\n{divider}"),
    )
    .expect_err("ngspice has no measure operand on .print");
    assert!(
        refused.contains("'mx'") && refused.contains("is unavailable"),
        "{refused}"
    );
}

/// A continuous `_CONT` measure named on a Xyce `.PRINT` card prints its
/// latest record at each row, its default before the first: Xyce 7.10 steps
/// `WHEN v(1)=0.2` of this PWL through 6.25e-4, 4e-3, 6.25e-3 and 8.75e-3 on
/// the first row at or after each crossing, the `CROSS=2` one starts at the
/// second crossing, `CROSS=LAST` follows every crossing and `CROSS=-2`
/// trails one crossing behind (MEASURE_CONT/FindWhenTestTran.cir.prn).
#[test]
fn xyce_prints_a_continuous_measure_as_its_latest_record() {
    let tran = print_run(
        "print_measure_cont",
        "xyce",
        "* continuous WHEN\nV1 1 0 pwl(0 0.1 2.5m 0.5 5m 0 7.5m 0.4 10m 0)\nR1 1 0 100\n\
         .tran 0 10m\n.print tran v(1) wc wc2 wlast wneg2\n\
         .measure tran_cont wc when v(1)=0.2\n.measure tran_cont wc2 when v(1)=0.2 cross=2\n\
         .measure tran_cont wlast when v(1)=0.2 cross=last\n\
         .measure tran_cont wneg2 when v(1)=0.2 cross=-2\n.end\n",
    )
    .expect("TRAN run");
    let time = csv_column(&tran, "time");
    // The `from_end`-th latest of `crossings` each row has reached, else 0.
    let expected = |crossings: &[f64], from_end: usize| {
        time.iter()
            .map(|&point| {
                let reached = crossings
                    .iter()
                    .filter(|&&crossing| crossing <= point * (1.0 + 1e-12))
                    .count();
                reached
                    .checked_sub(from_end)
                    .map_or(0.0, |index| crossings[index])
            })
            .collect::<Vec<_>>()
    };
    let crossings = [6.25e-4, 4e-3, 6.25e-3, 8.75e-3];
    for (name, expected) in [
        ("wc", expected(&crossings, 1)),
        ("wc2", expected(&crossings[1..], 1)),
        ("wlast", expected(&crossings, 1)),
        ("wneg2", expected(&crossings, 2)),
    ] {
        let printed = csv_column(&tran, name);
        assert_eq!(printed.len(), time.len(), "{name}");
        for (row, (actual, expected)) in printed.iter().zip(expected).enumerate() {
            assert!(
                (actual - expected).abs() <= 1e-9 * expected.max(1e-3),
                "{name} row {row} at {}: {actual}, expected {expected}",
                time[row]
            );
        }
    }
}

#[test]
fn xyce_print_dc_projects_accepted_parameters_and_live_measurements() {
    let source = "print\n.param p=1 q={2*p} unmeasured={3*p}\nV1 out 0 {q}\nR1 out 0 1k\n.dc p 1 3 1\n.meas dc measured MAX {q}\n.meas dc_cont crossing FIND {q} WHEN V(out)=4 CROSS=1\n.print dc V(out) {q} {unmeasured} measured crossing\n.end\n";
    let dc = print_run("print_bound_dc", "xyce", source).unwrap();
    for name in ["V(out)", "{q}", "measured"] {
        assert_rows(name, &csv_column(&dc, name), [2., 4., 6.]);
    }
    assert_rows("unmeasured", &csv_column(&dc, "{unmeasured}"), [3., 6., 9.]);
    assert_rows("crossing", &csv_column(&dc, "crossing"), [0., 4., 4.]);
}

#[test]
fn dc_print_waits_for_the_accepted_crossing_even_after_a_nested_reset() {
    for (axis, first, second) in [("3 1 -1", 6., 2.), ("1 3 1", 2., 6.)] {
        let edge = if first == 6. { "FALL" } else { "RISE" };
        let deck = format!(
            "print\n.param p=1 q={{2*p}} outer=0\nV1 out 0 {{q}}\nV2 other 0 {{outer}}\nR1 out 0 1k\nR2 other 0 1k\n.dc p {axis} outer 0 1 1\n.meas dc_cont crossing FIND {{q+outer}} WHEN V(out)=4 CROSS=1\n.meas dc_cont late FIND {{q}} WHEN {{V(out)+outer}}=5 CROSS=1\n.meas dc_cont secondOnly FIND {{q}} WHEN {{V(out)+3*outer}}=7 CROSS=1\n.meas dc_cont interval TRIG V(out) VAL=3 {edge}=1 TARG V(out) VAL=5 {edge}=1\n.print dc V(out) crossing late secondOnly interval\n.end\n"
        );
        let dc = print_run("print_nested_dc", "xyce", &deck).unwrap();
        assert_rows(
            "V(out)",
            &csv_column(&dc, "V(out)"),
            [first, 4., second, first, 4., second],
        );
        assert_rows(
            "crossing",
            &csv_column(&dc, "crossing"),
            [0., 4., 4., 0., 5., 5.],
        );
        assert_rows(
            "secondOnly",
            &csv_column(&dc, "secondOnly"),
            [0., 0., 0., 0., 4., 4.],
        );
        assert_rows(
            "interval",
            &csv_column(&dc, "interval"),
            [0., 0., 1., 0., 0., 1.],
        );
        let first_rows = if first == 6. {
            [0., 5., 5.]
        } else {
            [0., 0., 5.]
        };
        assert_rows(
            "late",
            &csv_column(&dc, "late"),
            first_rows.into_iter().chain([0., 4., 4.]),
        );
    }
}
