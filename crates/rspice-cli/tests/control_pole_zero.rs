//! PZ control results use the ordinary exports and atomic script publication.
mod common;
use common::run_to as run;
use rspice_core::execution::{AnalysisResultDocument, ResultPayload, SignalUnit};
use std::process::Command;

const RLC: &str = "PZ\nV1 in 0 0\nR1 in mid 1\nL1 mid out 1\nC1 out 0 1\n";

#[test]
fn direct_and_control_pz_publish_identical_typed_roots_and_complex_prints() {
    let dir = common::test_dir("control-pz-routes");
    let mut payloads = Vec::new();
    for (route, cards) in [
        ("direct", ".pz in 0 out 0 vol pz"),
        (
            "explicit",
            ".control\npz in 0 out 0 vol pz\nlet saved = pz1.pole(1)\nprint pole(1) saved\n.endc",
        ),
        (
            "run",
            ".pz in 0 out 0 vol pz\n.control\nrun\nprint pz1.pole(1)\n.endc",
        ),
    ] {
        let deck = dir.join(format!("{route}.cir"));
        std::fs::write(&deck, format!("{RLC}{cards}\n.end\n")).unwrap();
        let checked = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "check"])
            .arg(&deck)
            .arg("--json")
            .output()
            .unwrap();
        assert!(checked.status.success(), "{route}: {checked:?}");
        let report: serde_json::Value = serde_json::from_slice(&checked.stdout).unwrap();
        assert_eq!(report["valid"], true, "{route}: {report}");
        let result = run(&deck, &dir.join(format!("{route}.json")), "json");
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let path = dir.join(if route == "direct" {
            "direct.json".into()
        } else {
            format!("{route}.pz-001.json")
        });
        let document =
            AnalysisResultDocument::from_json(&std::fs::read_to_string(path).unwrap()).unwrap();
        let ResultPayload::PoleZero(payload) = document.payload() else {
            panic!("PZ")
        };
        assert_eq!(payload.root_unit, Some(SignalUnit::RadianPerSecond));
        assert_eq!(payload.gain_unit, Some(SignalUnit::Dimensionless));
        assert_eq!(payload.poles.len(), 2);
        assert!((payload.poles[0].real + 0.5).abs() < 1e-9);
        assert!((payload.poles[0].imaginary - 3.0_f64.sqrt() / 2.0).abs() < 1e-9);
        payloads.push(payload.clone());
        if route != "direct" {
            let print: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.join(format!("{route}.control-001.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(print["traces"][0]["y"]["unit"], "rad/s");
            assert!(
                (print["traces"][0]["y"]["samples"][0][1].as_f64().unwrap() - 3.0_f64.sqrt() / 2.0)
                    .abs()
                    < 1e-9
            );
        }
    }
    assert_eq!(payloads[0], payloads[1]);
    assert_eq!(payloads[0], payloads[2]);
}

#[test]
fn invalid_root_after_a_successful_pz_preserves_existing_outputs() {
    let dir = common::test_dir("control-pz-rollback");
    let deck = dir.join("invalid.cir");
    std::fs::write(
        &deck,
        format!("{RLC}.control\npz in 0 out 0 vol pz\nprint pole(9)\n.endc\n.end\n"),
    )
    .unwrap();
    let existing = dir.join("result.pz-001.json");
    std::fs::write(&existing, "previous result\n").unwrap();
    let output = run(&deck, &dir.join("result.json"), "json");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unavailable"));
    assert_eq!(
        std::fs::read_to_string(existing).unwrap(),
        "previous result\n"
    );
    assert!(!dir.join("result.control-001.json").exists());
}

#[test]
fn explicit_studies_publish_domains_and_operator_certificates_separately() {
    let dir = common::test_dir("pz-study");
    let run = |body: &str, args: &[&str]| {
        std::fs::write(dir.join("stage.va"),format!("module stage(i,o); inout i,o; electrical i,o; analog I(o) <+ V(o)-({body}); endmodule")).unwrap();
        std::fs::write(dir.join("stage.cir"),
            "* standalone PZ study\ni1 0 i dc 0 ac 1\nri i 0 1\nx1 i o stage\n.va \"stage.va\" stage\n.pz i 0 o 0 cur pz\n.end\n").unwrap();
        Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args(["--quiet", "pz-study", "stage.cir", "--json"])
            .args(args)
            .output()
            .unwrap()
    };
    let sampled = "zi_nd(V(i), '{1.0,-0.25}, '{1.0,-0.5}, 1e-3)";
    let delay = "absdelay(V(i),1e-3)";
    let qualified = run(sampled, &["--method", "sampled", "--max-hz", "400"]);
    assert!(qualified.status.success(), "{qualified:?}");
    let data: serde_json::Value = serde_json::from_slice(&qualified.stdout).unwrap();
    assert_eq!(data["schema"], "rspice.pz-study.v1");
    assert_eq!(data["domain"], "z");
    assert_eq!(data["sites"][0]["nyquist_hz"], 500.0);
    let reference = &data["reference"];
    let theta = std::f64::consts::TAU * reference["frequency_hz"].as_f64().unwrap() * 1e-3;
    let z = rspice_core::Complex64::from_polar(1.0, theta);
    let expected = (z - 0.25) / (z - 0.5);
    assert!((reference["gain"][0].as_f64().unwrap() - expected.re).abs() < 1e-10);
    assert!((reference["gain"][1].as_f64().unwrap() - expected.im).abs() < 1e-10);
    assert!((data["poles"][0][0].as_f64().unwrap() - 0.5).abs() < 1e-10);
    let qualified = run(
        delay,
        &[
            "--method",
            "delay-pade",
            "--max-hz",
            "50",
            "--max-operator-error",
            "0.003",
        ],
    );
    assert!(qualified.status.success(), "{qualified:?}");
    let data: serde_json::Value = serde_json::from_slice(&qualified.stdout).unwrap();
    assert_eq!(data["domain"], "s");
    assert_eq!(data["method"], "delay-pade");
    assert!(data["sites"][0]["operator_error_bound"].as_f64().unwrap() < 0.003);
    assert!((data["zeros"][0][0].as_f64().unwrap() - 2000.0).abs() < 1e-8);
    for (body, method, limit, needle) in [
        (sampled, "sampled", "500", "Nyquist"),
        (delay, "delay-pade", "50", "--max-operator-error"),
    ] {
        let refused = run(body, &["--method", method, "--max-hz", limit]);
        assert!(!refused.status.success(), "{refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr)
                .lines()
                .take_while(|line| !line.starts_with("Suggestion:"))
                .any(|reason| reason.contains(needle)),
            "{refused:?}"
        );
        assert!(refused.stdout.is_empty());
    }
}
