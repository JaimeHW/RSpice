//! Every deck command shares includes, dialect and parameter override semantics.
mod common;

use common::test_dir;
use std::process::Command;

#[test]
fn includes_and_strict_parameter_overrides_agree_across_commands() {
    let dir = test_dir("input_contract");
    let library = dir.join("library");
    std::fs::create_dir(&library).unwrap();
    std::fs::write(
        library.join("res.inc"),
        ".param rbot=1k\nR1 in out 1k\nR2 out 0 {rbot}\n",
    )
    .unwrap();
    let deck = dir.join("deck.cir");
    std::fs::write(
        &deck,
        "Shared input\nV1 in 0 1\n.include res.inc\n.op\n.end\n",
    )
    .unwrap();
    let config = dir.join("paths.toml");
    std::fs::write(
        &config,
        format!(
            "[paths]\ninclude_paths = [{}]\n",
            serde_json::to_string(&library.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    for command in ["run", "check", "info"] {
        for configured in [true, false] {
            let mut process = Command::new(env!("CARGO_BIN_EXE_rspice"));
            if configured {
                process.arg("--config").arg(&config);
            }
            process.args(["--quiet", command]).arg(&deck);
            if !configured {
                process.arg("-I").arg(&library);
            }
            process.args([
                "-D",
                "rbot=3k",
                "--redefined-params",
                "error",
                "--spice-dialect",
                "xyce",
            ]);
            if command == "run" {
                process
                    .args(["-f", "csv", "-o"])
                    .arg(dir.join("result.csv"));
            }
            let result = process.output().unwrap();
            assert!(
                result.status.success(),
                "{command}, configured={configured}: {result:?}"
            );
            if command == "run" {
                let result = std::fs::read_to_string(dir.join("result.csv")).unwrap();
                let output = result
                    .lines()
                    .find(|line| line.starts_with("V(OUT),"))
                    .unwrap()
                    .split(',')
                    .nth(1)
                    .unwrap()
                    .parse::<f64>()
                    .unwrap();
                assert!((output - 0.75).abs() < 1e-9, "{result}");
            }
        }
    }
}

#[test]
fn overrides_are_visible_to_conditionals_and_do_not_change_subcircuit_local_parameters() {
    let dir = test_dir("conditional_override");
    let deck = dir.join("deck.cir");
    std::fs::write(&deck, "Override binding\n.param mode=0\n.if (mode > 0)\nV1 in 0 1\n.else\nV1 in 0 9\n.endif\n.subckt load p n\n.param rbot=2k\nR1 p n {rbot}\n.ends\nX1 in 0 load\n.op\n.end\n").unwrap();
    let output = dir.join("out.csv");
    let result = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "run"])
        .arg(deck)
        .args([
            "-D",
            "mode=1",
            "-D",
            "rbot=3k",
            "--redefined-params",
            "error",
            "-f",
            "csv",
            "-o",
        ])
        .arg(&output)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let csv = std::fs::read_to_string(output).unwrap();
    let current = csv
        .lines()
        .find(|line| line.starts_with("I(V1),"))
        .unwrap()
        .split(',')
        .nth(1)
        .unwrap()
        .parse::<f64>()
        .unwrap();
    assert!((current + 0.0005).abs() < 1e-9, "{csv}");
}

fn run_summary(source: &str, args: &[&str], code: i32) -> serde_json::Value {
    let dir = test_dir("replay");
    std::fs::write(dir.join("deck.cir"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(&dir)
        .args(["run", "deck.cir", "--summary", "-"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{source} {args:?}: {output:?}"
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn root_defines_survive_replay_but_the_sweep_owns_its_parameter() {
    let deck = "* sweep\n.param k=2 p=1\nV1 out 0 {p*k}\nR1 out 0 1k\n\
        .step param p 1 3 1\n.op\n.meas op val param='k*p'\n\
        .assert rail expr='V(out)' max=6.5 level=error\n.end\n";
    for (source, args) in [
        (deck.replace("k=2", "k=3"), vec![]),
        (deck.to_owned(), vec!["-D", "k=3"]),
        (deck.replace("k=2", ""), vec!["-D", "k=3", "-D", "P=42"]),
    ] {
        let summary = run_summary(&source, &args, 3);
        let runs = summary["runs"].as_array().unwrap();
        let checks = summary["assertions"].as_array().unwrap();
        assert_eq!(runs.len(), 3);
        assert_eq!(checks.len(), 3);
        for (index, value) in [3.0, 6.0, 9.0].into_iter().enumerate() {
            assert_eq!(runs[index]["measurements"][0]["value"], value);
            assert_eq!(checks[index]["passed"], index < 2);
        }
        assert_eq!(checks[2]["violations"][0]["extreme"], 9.0);
    }
}

#[test]
fn replay_refolds_conditionals_and_derived_bindings_without_shadowing_local_names() {
    let deck = "* bindings\n.param p=1\n.param gain={p*k}\n\
        .if (gain > 5)\nV1 out 0 {gain+1}\n.else\nV1 out 0 {gain}\n.endif\n\
        .subckt load a\n.param k=2k\nR1 a 0 {k}\n.ends\nX1 out load\n\
        .step param p list 1 2\n.op\n.meas op voltage max V(out)\n\
        .meas op load_current max I(V1)\n.end\n";
    for (source, args) in [
        (deck.replace("p=1", "p=1 k=3"), vec![]),
        (deck.to_owned(), vec!["-D", "k=3"]),
    ] {
        let summary = run_summary(&source, &args, 0);
        for (index, value) in [3.0, 7.0].into_iter().enumerate() {
            let results = &summary["runs"][index]["measurements"];
            assert_eq!(results[0]["value"], value);
            let current = results[1]["value"].as_f64().unwrap();
            assert!((current + value / 2000.0).abs() < 1e-12);
        }
    }
}

#[test]
fn command_line_only_bindings_survive_dc_temperature_alter_and_corner_runs() {
    let deck = "* replay\n.param p=1\nV1 out 0 {p*k}\nR1 out 0 1k\n";
    for (cards, extra, expected) in [
        (".dc p 1 3 1\n.meas dc peak max V(out)", vec![], vec![9.0]),
        (
            ".temp 25 85\n.op\n.meas op vout max V(out)",
            vec![],
            vec![3.0, 3.0],
        ),
        (
            ".op\n.meas op vout max V(out)\n.alter high\n.param p=2",
            vec!["-j", "2"],
            vec![3.0, 6.0],
        ),
        (
            ".op\n.meas op vout max V(out)",
            vec!["--corners", "tt,ff"],
            vec![3.0, 3.0],
        ),
    ] {
        let source = format!("{deck}{cards}\n.end\n");
        let mut args = extra.clone();
        args.extend(["-D", "K=3"]);
        for summary in [
            run_summary(&source, &args, 0),
            run_summary(&source.replace("p=1", "p=1 k=3"), &extra, 0),
        ] {
            let runs = summary["runs"].as_array().unwrap();
            assert_eq!(runs.len(), expected.len());
            for (run, &value) in runs.iter().zip(&expected) {
                assert_eq!(run["measurements"][0]["value"], value, "{cards}");
            }
        }
    }
}

#[test]
fn ambiguous_command_line_bindings_are_usage_errors() {
    let dir = test_dir("duplicate_define");
    std::fs::write(
        dir.join("deck.cir"),
        "* duplicate\nV1 out 0 {k}\n.op\n.end\n",
    )
    .unwrap();
    for command in ["run", "check", "info"] {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args([command, "deck.cir", "-D", "k=1", "-D", "K=2"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("--define"));
    }
}

#[test]
fn explicit_profile_binds_measurement_windows_before_execution() {
    for (declared, selected, largest) in [
        ("xyce", "rspice", 1.5),
        ("xyce", "best", 1.5),
        ("xyce", "BEST_AVAILABLE", 1.5),
        ("best_available", "xyce", 1.0),
    ] {
        let deck = format!(
            "* window\nV1 1 0 1\nR1 1 0 1k\n.DC V1 1 2 1\n\
            .MEAS DC LARGEST MAX V(1) FROM=1 TO=1.5\n.options rspice_dialect={declared}\n.end\n"
        );
        let summary = run_summary(&deck, &["--spice-dialect", selected], 0);
        assert_eq!(
            summary["runs"][0]["measurements"][0]["value"], largest,
            "{declared} overridden by {selected}: {summary}"
        );
    }
}

#[test]
fn equivalent_declaration_and_override_produce_the_same_xyce_expression() {
    for (card, args) in [
        (".options rspice_dialect=xyce", &[][..]),
        ("", &["--spice-dialect", "xyce"][..]),
    ] {
        let deck = format!(
            "* equivalent inputs\nV1 a 0 0\nB1 out 0 V=log(100)\nR1 out 0 1k\n.dc V1 0 1 1\n\
             .meas dc result MAX v(out)\n{card}\n.end\n"
        );
        let summary = run_summary(&deck, args, 0);
        assert_eq!(
            summary["runs"][0]["measurements"][0]["value"], 2.0,
            "{summary}"
        );
    }
}

#[test]
fn profile_receipt_distinguishes_root_override_and_included_declarations() {
    let dir = test_dir("profile_origins");
    std::fs::write(
        dir.join("deck.cir"),
        "* root\n.options rspice_dialect=xyce\n.include vendor.lib\nV1 a 0 1\n.op\n.end\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("vendor.lib"),
        "* local\n.options rspice_dialect=ltspice\nR1 a 0 1k\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(&dir)
        .args([
            "--isolated",
            "run",
            "deck.cir",
            "--spice-dialect",
            "qspice",
            "--summary",
            "-",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let settings = summary["reproducibility"]["settings"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    let profile = &settings["input_profile"];
    assert_eq!(profile["name"], "qspice");
    assert_eq!(profile["rule_version"], 1);
    assert_eq!(profile["origin"], "command_line");
    let declared = &profile["declarations"];
    assert_eq!(declared[0]["profile"], "xyce");
    assert_eq!(declared[0]["root"], true);
    assert_eq!(declared[1]["profile"], "ltspice");
    assert_eq!(declared[1]["root"], false);
    assert_eq!(declared[1]["file"], "vendor.lib");
    assert_eq!(declared[1]["line"], 2);
    for key in ["matrix", "nonlinear", "timestep", "periodic"] {
        assert!(settings["numerics"]["policy"][key].is_string());
    }
}

#[test]
fn same_resolved_rlc_and_solver_give_identical_accepted_points() {
    let dir = test_dir("rlc_profile_equivalence");
    std::fs::write(
        dir.join("rlc.cir"),
        "Matched RLC\nV1 a 0 SIN(0 1 10k 0 0 0)\nR1 a b 1k\nL1 b c 1m\nC1 c 0 100n\n.tran 1u 100u\n.print tran V(c)\n.end\n",
    ).unwrap();
    let run = |profile: &str, solver: &str, reltol: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rspice"));
        cmd.current_dir(&dir).args([
            "--isolated",
            "--quiet",
            "run",
            "rlc.cir",
            "--spice-dialect",
            profile,
            "-f",
            "csv",
            "-o",
            "-",
        ]);
        if !solver.is_empty() {
            cmd.args(["--solver-policy", solver]);
        }
        if !reltol.is_empty() {
            cmd.args(["--reltol", reltol]);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{profile} {solver}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let table = String::from_utf8(out.stdout).unwrap();
        let points: Vec<String> = table
            .lines()
            .filter(|row| row.starts_with(|c: char| c.is_ascii_digit()))
            .map(str::to_owned)
            .collect();
        assert!(
            points.len() > 50,
            "{profile} {solver}: {} points",
            points.len()
        );
        points
    };
    // Leave every solver setting, including TMAX and tolerances, unstated.
    let native = run("rspice", "rspice", "");
    check_rlc_waveform(&native);
    for profile in ["rspice", "ngspice", "xyce", "ltspice", "qspice"] {
        assert_eq!(run(profile, "", ""), native, "{profile} default");
    }
    for solver in ["rspice", "ngspice", "xyce"] {
        let expected = run("rspice", solver, "1e-3");
        for profile in ["ngspice", "xyce", "ltspice", "qspice"] {
            let actual = run(profile, solver, "1e-3");
            assert_eq!(actual.len(), expected.len(), "{profile} {solver}");
            for (got, want) in actual.iter().zip(&expected) {
                assert_eq!(got, want, "{profile} {solver}");
            }
        }
        let refined = run("xyce", solver, "1e-6");
        assert!(
            refined.len() > expected.len(),
            "{solver} should respond to a tighter RELTOL"
        );
    }
}

#[test]
fn native_solver_defaults_preserve_plan_identity_and_requested_policy() {
    let dir = test_dir("implicit_native_digest");
    std::fs::write(
        dir.join("deck.cir"),
        "Matched controls\nV1 a 0 1\nR1 a 0 1k\n.options timeint erroption=1\n.options nonlin-tran deltaxtol=0.15\n.tran 1u 10u\n.end\n",
    ).unwrap();
    let run = |extra: &[&str]| -> serde_json::Value {
        let out = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args([
                "--isolated",
                "run",
                "deck.cir",
                "--spice-dialect",
                "xyce",
                "--summary",
                "-",
            ])
            .args(extra)
            .output()
            .unwrap();
        assert!(out.status.success(), "{extra:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let implicit = run(&[]);
    let native = run(&["--solver-policy", "rspice"]);
    let alternative = run(&["--solver-policy", "xyce"]);
    assert!(implicit["plan_digest"].is_string());
    assert_eq!(implicit["plan_digest"], native["plan_digest"]);
    assert_ne!(implicit["plan_digest"], alternative["plan_digest"]);
    let implicit = &implicit["reproducibility"];
    let native = &native["reproducibility"];
    assert_eq!(implicit["settings"], native["settings"]);
    assert!(implicit["overrides"]["solver_policy"].is_null());
    assert_eq!(native["overrides"]["solver_policy"], "Rspice");
}

#[test]
fn transient_receipt_explains_independent_analysis_controls() {
    let summary = run_summary(
        "solver controls\nV1 a 0 1\nR1 a 0 1k\n.options timeint reltol=9e-5\n.options nonlin-tran reltol=4e-3\n.tran 1u 10u\n.end\n",
        &[
            "--spice-dialect",
            "xyce",
            "--solver-policy",
            "rspice",
            "--reltol",
            "3e-6",
            "--hdl-event-rounding",
            "floor",
        ],
        0,
    );
    let settings = summary["reproducibility"]["settings"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    let n = &settings["numerics"];
    assert_eq!(n["policy"]["nonlinear"], "Native");
    assert_eq!(n["reltol"], 3e-6);
    assert_eq!(n["transient"]["lte_reltol"], 9e-5);
    assert_eq!(n["transient"]["lte_reltol_origin"], "timeint");
    assert_eq!(n["transient"]["newton_reltol"], 4e-3);
    assert_eq!(n["transient"]["newton_reltol_origin"], "nonlin_tran");
    assert_eq!(n["transient"]["nonlinear"], "Xyce");
    assert_eq!(settings["hdl"]["event_rounding"], "Floor");
}

/// Exact zero-state response of the 1 kΩ, 1 mH, 100 nF series circuit
/// driven by sin(2π × 10 kHz × t). The two real poles cancel the
/// particular solution's initial voltage and derivative.
fn check_rlc_waveform(points: &[String]) {
    let (r, l, c) = (1e3_f64, 1e-3_f64, 100e-9_f64);
    let omega = std::f64::consts::TAU * 10e3;
    let x = 1.0 - l * c * omega * omega;
    let y = r * c * omega;
    let denom = x * x + y * y;
    let (re, im) = (x / denom, -y / denom);
    let split = (r * r - 4.0 * l / c).sqrt();
    let (p, q) = ((-r + split) / (2.0 * l), (-r - split) / (2.0 * l));
    let a = (q * im - omega * re) / (p - q);
    let b = -im - a;
    let mut peak_error: f64 = 0.0;
    let mut end = 0.0;
    for point in points {
        let (t, v) = point.split_once(',').unwrap();
        let t: f64 = t.parse().unwrap();
        let v: f64 = v.parse().unwrap();
        let expected =
            re * (omega * t).sin() + im * (omega * t).cos() + a * (p * t).exp() + b * (q * t).exp();
        assert!(t.is_finite() && v.is_finite() && t >= end);
        end = t;
        peak_error = peak_error.max((v - expected).abs());
    }
    assert!((end - 100e-6).abs() < 1e-15);
    // Keep the entire waveform within one microvolt of the analytic
    // solution on this grid, including the startup boundary layer.
    assert!(peak_error < 1e-6, "peak RLC error {peak_error:e} V");
}

#[test]
fn gated_source_and_classic_mos_ring_keep_the_native_grid() {
    let dir = test_dir("native_gate_ring");
    let gate =
        "Gate\nB1 a 0 V={IF(TIME>0.5m,1,0)}\nR1 a 0 1k\n.tran 1u 1m\n.print tran v(a)\n.end\n";
    let ring = "Ring
VDD vdd 0 3.3
.subckt inv a y vdd
MP y a vdd vdd pm W=4u L=0.5u
MN y a 0 0 nm W=2u L=0.5u
CL y 0 5f
.ends
X1 n1 n2 vdd inv
X2 n2 n3 vdd inv
X3 n3 n4 vdd inv
X4 n4 n5 vdd inv
X5 n5 n1 vdd inv
.ic v(n1)=0 v(n2)=3.3 v(n3)=0 v(n4)=3.3 v(n5)=0
.model nm NMOS(LEVEL=1 VTO=0.7 KP=110u GAMMA=0.4 LAMBDA=0.04 PHI=0.7 TOX=10n CGSO=200p CGDO=200p)
.model pm PMOS(LEVEL=1 VTO=-0.8 KP=50u GAMMA=0.5 LAMBDA=0.05 PHI=0.8 TOX=10n CGSO=200p CGDO=200p)
.tran 50p 2n 0 10p uic
.print tran v(n1) v(n3)
.end
";
    for (card, source) in [("gate.cir", gate), ("ring.cir", ring)] {
        std::fs::write(dir.join(card), source).unwrap();
        let run = |profile| {
            let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
                .current_dir(&dir)
                .args([
                    "--isolated",
                    "--quiet",
                    "run",
                    card,
                    "--spice-dialect",
                    profile,
                    "--no-store",
                    "-f",
                    "csv",
                    "-o",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{card} {profile}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .filter(|row| row.starts_with(|c: char| c.is_ascii_digit()))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let expected = run("rspice");
        assert!(expected.len() > 100);
        let rising = expected
            .iter()
            .map(|row| row.split(',').nth(1).unwrap().parse::<f64>().unwrap())
            .collect::<Vec<_>>();
        let threshold = if card == "gate.cir" { 0.5 } else { 1.65 };
        let crossings = rising
            .windows(2)
            .filter(|pair| pair[0] < threshold && pair[1] >= threshold)
            .count();
        if card == "gate.cir" {
            assert_eq!(crossings, 1);
        } else {
            assert!(crossings >= 3);
        }
        for profile in ["ngspice", "xyce", "ltspice", "qspice"] {
            let actual = run(profile);
            assert_eq!(actual.len(), expected.len(), "{card} {profile}");
            for (got, want) in actual.iter().zip(&expected) {
                assert_eq!(got, want, "{card} {profile}");
            }
        }
    }
}

// Project just the instructions in this fixture. Ignore file names, spelling,
// diagnostic spans and profile tags. New fields here have no runtime cost.
#[test]
fn input_profile_keeps_resolved_experiment_separate_from_provenance() {
    use rspice_core::config::NumericalPolicy;
    use rspice_core::{Engine, Netlist};
    type ResolvedModel = (String, String, Vec<(String, f64)>);
    #[derive(Debug, PartialEq)]
    struct Experiment {
        topology: Vec<(String, Vec<String>, String)>,
        models: Vec<ResolvedModel>,
        initial: Vec<(String, Option<String>, f64)>,
        commands: Vec<String>,
        measurements: Vec<(String, String)>,
        bindings: Vec<(std::path::PathBuf, Option<String>, Option<String>)>,
        sampling: String,
        seed: Option<u64>,
        temp: f64,
        algorithms: NumericalPolicy,
        tolerances: [f64; 4],
        operation: String,
        gain: f64,
    }
    // Use the same coordinate tolerance in every resolved experiment.
    // Xyce otherwise matches accepted rows with an absolute 1 ps default.
    let read = |profile: &str, power: &str| {
        let source = format!(
            "Equivalent experiments
.options rspice_dialect={profile} rspice_statistics=nominal seed=19 temp=25
.param gain={{{power}}}
V1 in 0 PULSE(0 1 1n 2n 2n 50n 100n)
R1 in out 1k
C1 out 0 1n
.model dm D(IS=1e-12 N=1.5)
D1 out 0 dm
.ic V(out)=0.1
.tran 1n 1u 0 5n uic
.meas tran sample FIND V(out) AT=100n MINVAL=1e-16
.dc V1 0 1 0.1
.va \"gain.va\" gain_block
.end\n"
        );
        let n = Netlist::parse(&source).unwrap();
        assert_eq!(n.ast_overlay().input_profile.name(), profile);
        let engine = Engine::default().resolved_for_netlist(&n);
        let config = engine.config();
        let experiment = Experiment {
            topology: n
                .elements
                .iter()
                .map(|e| {
                    use rspice_core::circuit::VoltageSources;
                    use rspice_core::netlist::{ElementKind, PulseTimingRule, SourceSpec};
                    // A source carries its own input profile into subcircuits.
                    // Check that policy separately and compare the actual timing.
                    let kind = match &e.kind {
                        ElementKind::VoltageSource(spec @ SourceSpec::Pulse {
                            v1, v2, pulse_count, width_defaults_to_zero, timing_rule, ..
                        }) => {
                            let rule = if profile == "qspice" {
                                PulseTimingRule::Qspice
                            } else {
                                PulseTimingRule::Dialect
                            };
                            assert_eq!(*timing_rule, rule, "{profile}");
                            let timing = VoltageSources::resolve_source_pulse_timing_with_defaults(
                                spec, 1e-9, 1e-6, n.parse_dialect(),
                            ).unwrap();
                            assert_eq!(timing, (1e-9, 2e-9, 2e-9, 50e-9, 100e-9));
                            format!("PULSE {v1:?} {v2:?} {timing:?} {pulse_count:?} {width_defaults_to_zero}")
                        }
                        kind => format!("{kind:?}"),
                    };
                    (e.name.clone(), e.nodes.clone(), kind)
                })
                .collect(),
            models: n
                .models
                .iter()
                .map(|m| (m.name.clone(), m.model_type.clone(), m.params.clone()))
                .collect(),
            initial: n
                .initial_conditions
                .iter()
                .map(|v| (v.node.clone(), v.reference.clone(), v.voltage))
                .collect(),
            commands: n
                .analyses
                .iter()
                .map(|analysis| format!("{analysis:?}"))
                .collect(),
            measurements: n
                .measurements
                .iter()
                .map(|m| {
                    // FIND keeps the author's capitalization in some profiles.
                    let mut measure = m.measure_type.clone();
                    let rspice_core::netlist::measure::MeasureType::Find { signal, .. } =
                        &mut measure
                    else {
                        panic!("expected FIND");
                    };
                    signal.make_ascii_uppercase();
                    (m.name.clone(), format!("{measure:?}"))
                })
                .collect(),
            bindings: n
                .veriloga_includes
                .iter()
                .map(|v| {
                    (
                        v.file_path.clone(),
                        v.model_name.clone(),
                        v.selected_module.clone(),
                    )
                })
                .collect(),
            sampling: format!("{:?}", n.params.statistical_mode()),
            seed: n.options.seed,
            temp: config.temperature,
            algorithms: config.resolved_transient_numerical_policy(),
            tolerances: [
                config.resolved_voltage_reltol(),
                config.resolved_voltage_abstol(),
                config.resolved_transient_lte_reltol(),
                config.resolved_transient_nonlinear_reltol(),
            ],
            operation: format!("{:?}", n.params.parse_expression(power).unwrap()),
            gain: n.params.get("gain").unwrap(),
        };
        assert_eq!(
            (
                experiment.topology.len(),
                experiment.models.len(),
                experiment.initial.len(),
                experiment.commands.len(),
                experiment.measurements.len(),
                experiment.bindings.len()
            ),
            (4, 1, 1, 2, 1, 1)
        );
        experiment
    };
    let square = read("rspice", "3**2");
    assert_eq!(square.gain, 9.);
    assert_eq!(square.seed, Some(19));
    assert_eq!(square.algorithms, NumericalPolicy::NATIVE);
    for profile in ["ngspice", "xyce", "ltspice", "qspice"] {
        assert_eq!(read(profile, "3**2"), square, "{profile}");
    }
    assert_eq!(read("qspice", "3^2"), square);
    let xor = read("ltspice", "3^2");
    assert_ne!(xor.operation, square.operation);
    assert_eq!(xor.gain, 0.);
    assert_eq!(xor.algorithms, square.algorithms);
}

#[test]
fn continuous_crossings_follow_the_signal_on_each_accepted_grid() {
    // The PRN files report a staircase at vendor-specific sample times.
    // Check the PWL crossings and slopes independently, then require each
    // change to become visible at the first accepted point past its event.
    let dir = test_dir("continuous_grid");
    let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/xyce/Netlists/MEASURE_CONT");
    let when = [0.000625, 0.004, 0.00625, 0.00875];
    for (deck, name, times, values) in [
        ("FindWhenTestTran.cir", "WHENCROSSCONTTEST2", when, when),
        (
            "DerivTestTran.cir",
            "DERIVCROSSCONTTEST2",
            [0.000625, 0.004, 0.0062, 0.0087],
            [160., -200., 0.4 / 0.0024, -0.4 / 0.0026],
        ),
    ] {
        let mut previous_count = None;
        for (iteration, options) in [vec![], vec!["--max-step", "3.3e-6"]].iter().enumerate() {
            let receipt = dir.join(format!("{deck}.{iteration}.json"));
            let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
                .current_dir(&dir)
                .args(["--isolated", "--quiet", "run"])
                .arg(corpus.join(deck))
                .args([
                    "--spice-dialect",
                    "xyce",
                    "--no-store",
                    "-f",
                    "csv",
                    "-o",
                    "-",
                    "--summary",
                ])
                .arg(&receipt)
                .args(options)
                .output()
                .unwrap();
            // These upstream decks also request impossible events, including
            // a fifth crossing. Only their negative controls should fail.
            let summary: serde_json::Value =
                serde_json::from_slice(&std::fs::read(receipt).unwrap()).unwrap();
            assert!(!output.status.success());
            assert_eq!(summary["status"], "failed");
            let measures = summary["runs"][0]["measurements"].as_array().unwrap();
            let prefix = name.strip_suffix("CROSSCONTTEST2").unwrap();
            let mut failed: Vec<_> = measures
                .iter()
                .filter(|m| m["passed"] == false)
                .map(|m| {
                    assert!(m["value"].is_null());
                    let id = m["name"].as_str().unwrap();
                    id.strip_prefix(prefix).unwrap_or(id)
                })
                .collect();
            failed.sort_unstable();
            assert_eq!(
                failed,
                [
                    "ATCONTFAIL",
                    "CROSSCONTFAIL1",
                    "CROSSCONTFAIL2",
                    "CROSSCONTNEG5",
                    "CROSSNEG5",
                    "FALLCONTFAIL",
                    "FALLCONTNEG3",
                    "FALLNEG3",
                    "RISECONTFAIL",
                    "RISECONTNEG3",
                    "RISENEG3"
                ]
            );
            let events: Vec<_> = measures
                .iter()
                .filter(|event| event["name"] == name)
                .collect();
            assert_eq!(events.len(), 4);
            let close =
                |a: f64, b: f64| assert!((a - b).abs() <= 1e-11 * b.abs(), "{deck}: {a} vs {b}");
            for (index, event) in events.iter().enumerate() {
                assert_eq!(event["record_index"], index);
                close(event["event_axis"].as_f64().unwrap(), times[index]);
                close(event["value"].as_f64().unwrap(), values[index]);
            }
            let data = std::str::from_utf8(&output.stdout).unwrap();
            let mut lines = data.lines();
            let column = lines
                .next()
                .unwrap()
                .split(',')
                .position(|probe| probe.eq_ignore_ascii_case(name))
                .unwrap();
            let mut count = 0;
            let mut seen = [false; 5];
            for row in lines.take_while(|row| !row.starts_with('#') && !row.is_empty()) {
                let mut fields = row.split(',');
                let t: f64 = fields.next().unwrap().parse().unwrap();
                let actual = fields.nth(column - 1).unwrap().parse().unwrap();
                let n = times.partition_point(|event| *event <= t);
                seen[n] = true;
                close(actual, if n == 0 { 0. } else { values[n - 1] });
                count += 1;
            }
            assert!(seen.iter().all(|value| *value));
            if let Some(first) = previous_count {
                assert!(count > first);
            }
            previous_count = Some(count);
        }
    }
}

#[test]
fn tff_samples_the_same_six_edges_on_coarse_and_refined_grids() {
    // At 2012 ns CLK passes 1.8 V. T falls below 1 V at 2013 1/3 ns.
    // A step ending after both crossings must still toggle at this clock.
    // Xyce 7.10 misses the sixth edge on its default grid, but captures it
    // with 5, 2, 1, 0.5 and 0.2 ns ceilings.
    let dir = test_dir("tff_crossings");
    let input = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/xyce/Netlists/DIGITAL/tff_unit_test.cir");
    for flags in [
        vec![],
        vec!["--max-step", "1e-9"],
        vec!["--solver-policy", "xyce"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args(["--isolated", "--quiet", "run"])
            .arg(&input)
            .args([
                "--spice-dialect",
                "xyce",
                "--no-store",
                "-f",
                "csv",
                "-o",
                "-",
            ])
            .args(&flags)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let data = std::str::from_utf8(&output.stdout).unwrap();
        let mut rows = data.lines();
        let q = rows
            .next()
            .unwrap()
            .split(',')
            .position(|v| v.eq_ignore_ascii_case("V(Q_OUT)"))
            .unwrap();
        let mut last_high = true;
        let mut edges = Vec::new();
        for row in rows.take_while(|row| !row.starts_with('#') && !row.is_empty()) {
            let mut fields = row.split(',');
            let time = fields.next().unwrap().parse::<f64>().unwrap();
            let high = fields.nth(q - 1).unwrap().parse::<f64>().unwrap() >= 1.5;
            if high != last_high {
                edges.push(time);
                last_high = high;
            }
        }
        assert_eq!(edges.len(), 6, "{flags:?}: {edges:?}");
        for (i, edge) in edges.iter().enumerate() {
            // 20 ns propagation delay plus the finite 5 ns ramp.
            let start = (1032. + i as f64 * 200.) * 1e-9;
            assert!(
                (start..=start + 5e-9).contains(edge),
                "{flags:?}: {edges:?}"
            );
        }
    }
}
