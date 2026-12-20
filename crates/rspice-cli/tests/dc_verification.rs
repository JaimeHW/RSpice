//! Every DC check reads the physical row that produced the solved voltages.
mod common;
use serde_json::Value;
use std::process::Command;

fn summary(deck: &str, args: &[&str], code: i32) -> Value {
    let dir = common::test_dir("dc_check");
    std::fs::write(dir.join("circuit.cir"), deck).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(&dir)
        .args([
            "--quiet",
            "--error-format",
            "json",
            "run",
            "circuit.cir",
            "--summary",
            "-",
        ])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{deck} {args:?} {output:?}"
    );
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["passed"], code == 0, "{doc}");
    doc
}

#[test]
fn dc_uses_the_solution_bindings_for_derived_and_direct_parameters() {
    let deck = include_str!("fixtures/cli_release/param.cir");
    for args in [&[][..], &["-D", "P=42"]] {
        let doc = summary(deck, args, 3);
        let measures = doc["runs"][0]["measurements"].as_array().unwrap();
        assert_eq!(measures.len(), 3);
        for m in measures {
            assert_eq!(m["value"], 6.0, "{m}");
        }
        let span = &doc["assertions"][0]["violations"][0];
        assert_eq!(span["extreme"], 6.0, "{doc}");
        assert_eq!(span["start"], 2.0);
        assert_eq!(span["end"], 3.0);
    }
}

#[test]
fn dc_function_free_parameters_and_continuous_checks_follow_the_grid() {
    let deck = "test\n.param p=1 q={p*2}\n.func f(x) {q+x}\nV1 out 0 {q}\nR1 out 0 1k\n.dc p 1 3 1\n.meas dc foo MAX {f(0)}\n.meas dc_cont crossing FIND {f(1)} WHEN V(out)=4 CROSS=1\n.assert rail expr='f(0)' max=3 level=ERROR\n.end\n";
    let doc = summary(deck, &[], 3);
    assert_eq!(doc["runs"][0]["measurements"][0]["value"], 6.0, "{doc}");
    assert_eq!(doc["runs"][0]["measurements"][1]["value"], 5.0, "{doc}");
    assert_eq!(
        doc["assertions"][0]["violations"][0]["extreme"], 6.0,
        "{doc}"
    );
}

#[test]
fn ascending_and_descending_duration_includes_equality_and_single_points() {
    for axis in ["0 1 0.25", "1 0 -0.25"] {
        for (duration, ceiling, code) in [
            (0.0, 0.5, 3),
            (0.25, 0.5, 3),
            (0.26, 0.5, 0),
            (0.0, 0.75, 3),
            (0.01, 0.75, 0),
            (0.0, 1.0, 0),
        ] {
            let deck = format!(
                "test\nV1 out 0 1\nR1 out 0 1k\n.dc V1 {axis}\n.assert rail expr='V(out)' max={ceiling} level=error duration={duration}\n.end\n"
            );
            let doc = summary(&deck, &[], code);
            let spans = doc["assertions"][0]["violations"].as_array().unwrap();
            assert_eq!(spans.len(), usize::from(code == 3), "{doc}");
            if let Some(span) = spans.first() {
                assert_eq!(span["extreme"], 1.0);
                let length =
                    (span["end"].as_f64().unwrap() - span["start"].as_f64().unwrap()).abs();
                assert_eq!(length, 0.75 - ceiling);
            }
        }
    }
}

#[test]
fn nested_violations_close_at_each_primary_restart() {
    // Row 2 of each grid and row 1 of the next both fail. Measuring
    // across that jump would manufacture a span 1 V long.
    for primary in ["1 0 -1", "0 1 1"] {
        for (duration, code) in [(0.0, 3), (0.1, 0)] {
            let deck = format!(
                "nested\n.param p=1 scale=1\n.param q={{p+scale}}\nV1 out 0 {{q}}\nR1 out 0 1k\n.dc p {primary} scale 1 2 1\n.meas dc voltage MAX V(out)\n.meas dc computed MAX {{q}}\n.assert middle expr='q' min=1.5 max=2.5 level=error duration={duration}\n.end\n"
            );
            let doc = summary(&deck, &[], code);
            let measures = doc["runs"][0]["measurements"].as_array().unwrap();
            assert_eq!(measures[0]["value"], 3.0, "{doc}");
            assert_eq!(measures[1]["value"], 3.0, "{doc}");
            let spans = doc["assertions"][0]["violations"].as_array().unwrap();
            assert_eq!(spans.len(), if code == 3 { 2 } else { 0 }, "{doc}");
            for span in spans {
                assert_eq!(span["start"], span["end"]);
            }
        }
    }
}

#[test]
fn outer_parameter_replay_survives_an_independent_inner_sweep_and_control() {
    for commands in [
        ".dc V2 0 1 1 p 1 3 1",
        ".control\ndc V2 0 1 1 p 1 3 1\n.endc",
    ] {
        let deck = format!(
            "outer\n.param p=1 q={{p*2}}\nV1 out 0 {{q}}\nV2 x 0 0\nR1 out x 1k\n{commands}\n.meas dc computed MAX {{q}}\n.assert upper expr='q' max=3 level=error duration=1\n.end\n"
        );
        let doc = summary(&deck, &[], 3);
        assert_eq!(doc["runs"][0]["measurements"][0]["value"], 6.0, "{doc}");
        assert_eq!(
            doc["assertions"][0]["violations"].as_array().unwrap().len(),
            2,
            "{doc}"
        );
    }
}

#[test]
fn missing_derived_binding_never_reuses_the_nominal_value() {
    let deck = "missing\n.param p=1\n.if (p<2)\n.param q={2*p}\n.endif\nV1 a 0 {p}\nR1 a 0 1k\n.dc p 1 3 1\n.meas dc x MAX {q}\n.end\n";
    let doc = summary(deck, &[], 80);
    let run = &doc["runs"][0];
    assert!(
        run["error"]
            .as_str()
            .unwrap()
            .contains("'Q' has no numeric binding at point 2"),
        "{doc}"
    );
    assert!(run["measurements"][0]["value"].is_null());
}

#[test]
fn nested_delay_counts_scalar_events_globally_and_pairs_continuous_events_per_sweep() {
    for (trigger, expected) in [("p-4*outer", None), ("p+0.5*outer", Some(1.0))] {
        // In segment 1 the trigger is at 1 but there is no target. Segment
        // 2 reaches the target at 1.5. Only the second deck also triggers
        // there, at 0.5. DC_CONT pairs within an inner sweep, whereas the
        // scalar selects the first occurrence of each clause in the full DC.
        let source = format!(
            "nested delay\n.param p=1 outer=0\nV1 trig 0 {{{trigger}}}\nV2 targ 0 {{p+4*(1-outer)}}\nR1 trig 0 1k\nR2 targ 0 1k\n.dc p 0 2 1 outer 0 1 1\n.meas dc_cont delay TRIG V(trig) VAL=1 RISE=1 TARG V(targ) VAL=1.5 RISE=1\n.meas dc scalar TRIG V(trig) VAL=1 RISE=1 TARG V(targ) VAL=1.5 RISE=1\n.print dc V(trig) V(targ) delay scalar\n.end\n"
        );
        let dir = common::test_dir("nested_delay");
        let csv = dir.join("delay.csv");
        let doc = summary(
            &source,
            &[
                "--spice-dialect",
                "xyce",
                "-o",
                csv.to_str().unwrap(),
                "-f",
                "csv",
            ],
            if expected.is_some() { 0 } else { 3 },
        );
        let rows = doc["runs"][0]["measurements"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{doc}");
        let table = std::fs::read_to_string(csv).unwrap();
        for (name, value) in [("delay", expected), ("scalar", Some(0.5))] {
            let result = rows
                .iter()
                .find(|r| r["name"].as_str().unwrap().eq_ignore_ascii_case(name))
                .unwrap();
            assert_eq!(result["passed"], value.is_some(), "{doc}");
            assert_eq!(result["value"].as_f64(), value, "{doc}");
            let column = common::csv_column(&table, name);
            assert_eq!(
                column,
                [0., 0., 0., 0., 0., value.unwrap_or_default()],
                "{table}"
            );
        }
    }
}

#[test]
fn nested_delay_counts_real_crossings_but_never_interpolates_the_restart() {
    let source = include_str!("../../../tests/xyce/Netlists/MEASURE_DC/TrigTargTest2DC.cir");
    // Xyce's first and second downward crossings of 3 V occur at the
    // respective inner coordinates 3.8 and 2.3. The upward jump between
    // sweeps must never satisfy RISE=1 for the second measurement.
    let doc = summary(source, &["--spice-dialect", "xyce"], 3);
    let rows = doc["runs"][0]["measurements"].as_array().unwrap();
    let [first, second] = rows.as_slice() else {
        panic!("expected two measurements: {doc}")
    };
    assert_eq!(first["name"], "TRIGTARG1");
    assert_eq!(first["passed"], true, "{doc}");
    assert!(
        (first["value"].as_f64().unwrap() + 1.5).abs() < 1e-12,
        "{doc}"
    );
    assert_eq!(second["name"], "TRIGTARG2");
    assert_eq!(second["passed"], false, "{doc}");
    assert_eq!(second["error"], "Trigger condition not found", "{doc}");
}
