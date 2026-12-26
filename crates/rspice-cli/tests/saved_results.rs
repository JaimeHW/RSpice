//! Reuse the live run's accepted samples, with the source deck gone.
mod common;
use common::{passed, quiet_json_errors as invoke, test_dir};
use serde_json::Value;
use std::path::Path;
use std::process::Output;

const PEAK: &str = "vpeak MAX V(out) FROM=0 TO=1m";
const RISE: &str = "risetime TRIG V(out) VAL=0.5 RISE=1 TARG V(out) VAL=4.5 RISE=1";

fn document(out: Output) -> Value {
    passed(&out);
    serde_json::from_slice(&out.stdout).unwrap()
}

fn circuit(dir: &Path) -> Value {
    let deck = dir.join("input.sp");
    std::fs::write(&deck, include_str!("fixtures/cli_release/rc.sp")).unwrap();
    let summary = document(invoke(&[
        "run",
        deck.to_str().unwrap(),
        "-o",
        dir.join("wave.csv").to_str().unwrap(),
        "-f",
        "csv",
        "--summary",
        "-",
    ]));
    std::fs::remove_file(deck).unwrap();
    summary
}

#[test]
fn picosecond_measurements_agree_live_and_from_the_saved_record() {
    let dir = test_dir("picosecond");
    let deck = dir.join("triangle.cir");
    let probes = [
        ("early FIND V(in) AT=0.5p", 0.05),
        ("mid FIND V(in) AT=5p", 0.5),
        ("tip FIND V(in) AT=10p", 1.),
        ("control FIND V(in) AT=5p MINVAL=1e-18", 0.5),
        ("slope DERIV V(in) AT=5p", 1e11),
        ("found FIND V(in) WHEN V(in)=0.5", 0.5),
        ("up WHEN V(in)=0.5 RISE=1", 5e-12),
        ("down WHEN V(in)=0.5 FALL=1", 15e-12),
        ("second WHEN V(in)=0.5 CROSS=2", 15e-12),
        (
            "width TRIG V(in) VAL=0.5 RISE=1 TARG V(in) VAL=0.5 FALL=1",
            10e-12,
        ),
        ("mean AVG V(in) FROM=2p TO=8p", 0.5),
        ("area INTEG V(in) FROM=2p TO=8p", 3e-12),
        ("root RMS V(in) FROM=2p TO=8p", 0.28_f64.sqrt()),
        ("low MIN V(in) FROM=2p TO=8p", 0.2),
        ("high MAX V(in) FROM=2p TO=8p", 0.8),
    ];
    let mut source = String::from(
        "* triangle\nV1 in 0 PWL(0 0 10p 1 20p 0)\nR1 in 0 1k\n.tran 0.1p 20p 0 0.1p\n",
    );
    let store = dir.join("wave.rsr");
    let input = store.to_str().unwrap();
    let mut args = vec!["results", "measure", input, "--json"];
    for (probe, _) in probes {
        source.push_str(&format!(".meas tran {probe}\n"));
        args.extend(["--meas", probe]);
    }
    source.push_str(".end\n");
    std::fs::write(&deck, source).unwrap();
    let summary = document(invoke(&[
        "run",
        deck.to_str().unwrap(),
        "-o",
        dir.join("wave.csv").to_str().unwrap(),
        "-f",
        "csv",
        "--summary",
        "-",
    ]));
    std::fs::remove_file(deck).unwrap();
    let reply = document(invoke(&args));
    for (i, (probe, expected)) in probes.into_iter().enumerate() {
        let live = &summary["runs"][0]["measurements"][i]["value"];
        assert_eq!(*live, reply["measurements"][i]["value"], "{probe}");
        // The trapezoidal integral of a squared ramp has O(dt^2) error.
        let rel = if probe.starts_with("root ") {
            5e-5
        } else {
            1e-9
        };
        assert!(
            (live.as_f64().unwrap() - expected).abs() <= rel * expected,
            "{probe}: {live}"
        );
    }
    let past = invoke(&[
        "results",
        "measure",
        input,
        "--json",
        "--meas",
        "past FIND V(in) AT=20.25p",
    ]);
    assert_eq!(past.status.code(), Some(3), "{past:?}");
    let error = common::stderr_document(&past);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("outside the saved interval"),
        "{error}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn remeasure_is_identical_to_live_values_and_reports_failed_contracts() {
    let dir = test_dir("measure");
    let summary = circuit(&dir);
    let store = dir.join("wave.rsr");
    let input = store.to_str().unwrap();
    let index = document(invoke(&["results", "inspect", input, "--json"]));
    assert_eq!(index["schema"], "rspice.results.inspect");
    assert_eq!(index["remeasurable"], true);
    let section = &index["sections"][0];
    assert_eq!(section["fidelity"], "accepted_rows");
    assert_eq!(section["integrity"], "verified");
    assert_eq!(section["axis"]["unit"], "s");
    assert!(
        section["signals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("V(out)"))
                && s["unit"] == "V"),
        "{section}"
    );
    let reply = document(invoke(&[
        "results", "measure", input, "--meas", PEAK, "--meas", RISE, "--json",
    ]));
    assert_eq!(reply["schema"], "rspice.results.measure");
    assert_eq!(reply["passed"], true);
    assert_eq!(reply["measured"], 2);
    assert_eq!(reply["verified"], 0);
    for (i, unit) in ["V", "s"].iter().enumerate() {
        let m = &reply["measurements"][i];
        let live = &summary["runs"][0]["measurements"][i];
        assert_eq!(m["unit"], *unit, "{m}");
        assert_eq!(m["classification"], "measured");
        assert!(m["value"].is_number());
        assert_eq!(m["value"], live["value"], "{m} {live}");
        assert_eq!(m["name"], live["name"]);
    }
    let verified = document(invoke(&[
        "results",
        "measure",
        input,
        "--meas",
        "tau FIND v(out) AT=1m GOAL=5 TOL=0.01",
        "--json",
    ]));
    assert_eq!(verified["verified"], 1);
    assert_eq!(verified["measurements"][0]["classification"], "verified");
    let miss = invoke(&[
        "results",
        "measure",
        input,
        "--meas",
        "peak MAX V(out) GOAL=100 TOL=0.01",
        "--json",
    ]);
    assert_eq!(miss.status.code(), Some(3), "{miss:?}");
    let report: Value = serde_json::from_slice(&miss.stdout).unwrap();
    assert_eq!(report["passed"], false);
    assert_eq!(report["failed"], 1);
    assert_eq!(report["missing"], 0);
    assert!(report["measurements"][0]["value"].is_number());
    assert_eq!(
        common::stderr_document(&miss)["error"]["category"],
        "verification"
    );
}

#[test]
fn saved_evaluations_refuse_xyce_substitutions_but_keep_real_finite_values() {
    let dir = test_dir("finite");
    circuit(&dir);
    let store = dir.join("wave.rsr");
    let input = store.to_str().unwrap();
    let output = dir.join("plot.csv");
    let derive = |expr: &str| {
        invoke(&[
            "results",
            "derive",
            input,
            "--expression",
            expr,
            "-o",
            output.to_str().unwrap(),
            "--json",
        ])
    };
    let measure = |expr: &str| {
        invoke(&[
            "results",
            "measure",
            input,
            "--meas",
            &format!("peak MAX {{{expr}}}"),
            "--json",
        ])
    };
    let real = "V(out)*0+1e50";
    document(derive(real));
    let (_, rows) = common::read_numeric_csv(&output);
    assert!(rows.len() > 100 && rows.iter().all(|r| r[1] == Some(1e50)));
    assert_eq!(document(measure(real))["measurements"][0]["value"], 1e50);
    let prior = std::fs::read(&output).unwrap();
    for expr in [
        "V(out)*1e308",
        "V(out)*(-1e308)",
        "V(out)*1e308-V(out)*1e308",
    ] {
        for result in [derive(expr), measure(expr)] {
            assert_eq!(result.status.code(), Some(3), "{expr} {result:?}");
            assert!(result.stdout.is_empty());
            let error = common::stderr_document(&result);
            assert_eq!(error["error"]["category"], "verification");
            assert!(
                error["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("non-finite"),
                "{error}"
            );
        }
        assert_eq!(std::fs::read(&output).unwrap(), prior);
    }
}

#[test]
fn derive_evaluates_expressions_at_each_accepted_row_and_preserves_prior_outputs() {
    let dir = test_dir("derive");
    circuit(&dir);
    let store = dir.join("wave.rsr");
    let input = store.to_str().unwrap();
    let output = dir.join("plot.csv");
    let derive = |expr: &str, file: &Path| {
        invoke(&[
            "results",
            "derive",
            input,
            "--expression",
            expr,
            "--expression",
            "V(out)",
            "-o",
            file.to_str().unwrap(),
            "--json",
        ])
    };
    let receipt = document(derive("V(in)-V(out)", &output));
    assert_eq!(receipt["schema"], "rspice.results.derive");
    let (head, rows) = common::read_numeric_csv(&output);
    assert_eq!(head, ["time", "V(in)-V(out)", "V(out)"]);
    assert_eq!(rows.len() as u64, receipt["rows"]);
    assert!(rows.len() > 100);
    assert!(rows.iter().any(|r| r[1].unwrap() > 1.));
    for row in rows
        .iter()
        .filter(|r| r[0].unwrap() > 2e-7 && r[0].unwrap() < 9e-4)
    {
        assert!(
            (row[1].unwrap() + row[2].unwrap() - 5.).abs() < 1e-7,
            "{row:?}"
        );
    }
    let original = std::fs::read(&output).unwrap();
    for expr in [
        "V(absent)",
        "V(in)+TEMP",
        "V(in)*RAND()",
        "V(in)/0",
        "V(out)+",
        "V(out)",
        "V(out)\n.end",
        "V(in)} V(out) {V(in)",
    ] {
        let refused = derive(expr, &output);
        assert!(!refused.status.success(), "{expr} {refused:?}");
        assert_eq!(std::fs::read(&output).unwrap(), original);
    }
    for component in [
        rspice_results_store::StoreDir::MANIFEST,
        "runs/000000.rsr",
        "runs/new.csv",
    ] {
        let path = store.join(component);
        let bytes = std::fs::read(&path).ok();
        let refused = derive("V(in)", &path);
        assert_eq!(refused.status.code(), Some(2), "{refused:?}");
        assert_eq!(std::fs::read(&path).ok(), bytes);
    }
}

#[test]
fn no_missing_probe_window_default_projection_or_recovery_can_pass() {
    let dir = test_dir("missing");
    circuit(&dir);
    let store = dir.join("wave.rsr");
    let measure = |file: &Path, body: &str| {
        invoke(&[
            "results",
            "measure",
            file.to_str().unwrap(),
            "--meas",
            body,
            "--json",
        ])
    };
    let missing = measure(&store, "miss MAX V(absent)");
    let report: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(report["missing"], 1);
    assert_eq!(report["failed"], 0);
    assert!(report["measurements"][0]["value"].is_null());
    for body in [
        "peak MAX V(missing)",
        "peak MIN V(out) FROM=-1n",
        "peak MAX V(out) TO=2m",
        "val FIND V(out) AT=3m",
        "cross WHEN V(out)=2 TD=2m",
        "mz MAX D(out)",
        "p MAX {V(out)+TEMP}",
    ] {
        let refused = measure(&store, body);
        assert_eq!(refused.status.code(), Some(3), "{body} {refused:?}");
    }
    for body in [
        "peak MAX V(out) FROM=1m TO=1u",
        "absent MAX V(x) DEFAULT_VAL=0",
        "test PARAM=1",
        "x MAX V(out)\n.include missing",
        "test MAX V(out) FROM=1e-999",
        "test MAX {V(out)+1e-999}",
        "test MAX {V(out)+}",
    ] {
        let refused = measure(&store, body);
        assert!(!refused.status.success(), "{body} {refused:?}");
    }
    let table = dir.join("wave.csv");
    let inspect = document(invoke(&[
        "results",
        "inspect",
        table.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(inspect["remeasurable"], false);
    assert_eq!(inspect["sections"][0]["fidelity"], "sampled_table");
    assert_eq!(measure(&table, PEAK).status.code(), Some(3));
    let segment = store.join(rspice_results_store::StoreDir::segment_name(0));
    assert_eq!(measure(&segment, PEAK).status.code(), Some(3));
    let inspect = |path: &Path| {
        document(invoke(&[
            "results",
            "inspect",
            path.to_str().unwrap(),
            "--json",
        ]))
    };
    let standalone = inspect(&segment);
    assert_eq!(standalone["remeasurable"], false);
    assert_eq!(standalone["sections"][0]["integrity"], "unverified");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(segment)
        .unwrap();
    file.set_len(file.metadata().unwrap().len() - 1).unwrap();
    drop(file);
    assert_eq!(measure(&store, PEAK).status.code(), Some(3));
    let recovered = inspect(&store);
    assert_eq!(recovered["remeasurable"], false);
    let section = &recovered["sections"][0];
    assert_eq!(section["integrity"], "recovered");
    assert_eq!(section["fidelity"], "unverified_rows");
    assert!(section["notes"][0].as_str().unwrap().contains("END"));
    assert!(section["rows"].as_u64().unwrap() > 0);
    let prior = std::fs::read(&table).unwrap();
    let refused = invoke(&[
        "results",
        "derive",
        store.to_str().unwrap(),
        "--expression",
        "V(out)",
        "-o",
        table.to_str().unwrap(),
    ]);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert_eq!(prior, std::fs::read(table).unwrap());
}

#[test]
fn inspect_preserves_native_ticks_and_lists_real_stepped_section_names() {
    let dir = test_dir("inspect");
    let events = dir.join("events.vcd");
    std::fs::write(&events,"$timescale 1fs $end\n$scope module top $end\n$var wire 1 ! clk $end\n$upscope $end\n$enddefinitions $end\n#0\nx!\n#9007199254740993\n1!\n").unwrap();
    let report = document(invoke(&[
        "results",
        "inspect",
        events.to_str().unwrap(),
        "--json",
    ]));
    let section = &report["sections"][0];
    assert_eq!(section["fidelity"], "native_events");
    assert_eq!(section["axis"]["range"][1], 9007199254740993u64);
    assert_eq!(section["signals"][0]["changes"], 2);
    assert_eq!(section["signals"][0]["width"], 1);
    let raw = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rspice-core-base/tests/fixtures/ltspice/rc_step.raw"
    );
    let all = document(invoke(&["results", "inspect", raw, "--json"]));
    assert_eq!(all["sections"].as_array().unwrap().len(), 3);
    let second = document(invoke(&[
        "results",
        "inspect",
        raw,
        "--section",
        "2",
        "--json",
    ]));
    assert_eq!(second["sections"][0], all["sections"][1]);
    assert!(
        second["sections"][0]["name"]
            .as_str()
            .unwrap()
            .contains("r=2000")
    );
}
