//! Full mixed-signal regressions. Run with `cargo test -p rspice-cli --test sv_sar -- --ignored`.
mod common;

use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, process::Command};

const ORIGINAL: &str = include_str!("../../../tests/mixed-corpus/c04-sar8/net/sar8.v");
const SV: &str = include_str!("fixtures/cli_release/sar8_ff.sv");
// Mid-code staircase prescribed by C4's vin_codes.cir.
const CODES: [u8; 32] = [
    0, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 127, 128, 129, 144, 170, 191, 200, 233, 250, 254, 255,
    64, 63, 32, 31, 16, 15, 7, 6, 4, 192,
];
const BITS: [&str; 8] = ["B7", "B6", "B5", "B4", "B3", "B2", "B1", "B0"];
const VOLTAGES: [&str; 4] = ["v(top)", "v(cmp)", "v(code)", "v(vin)"];
const CLOCK: f64 = 100_000.0; // ps
const TOL: f64 = 2.0 + 1e-6; // 2 ps plus seconds conversion roundoff

struct Trace {
    time: Vec<f64>,
    volts: [Vec<f64>; 4],
    events: BTreeMap<String, Vec<(f64, bool)>>,
}

impl Trace {
    fn read(doc: &Value) -> Self {
        let time: Vec<_> = doc["axes"][0]["values"]["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_f64().unwrap() * 1e12)
            .collect();
        assert!(time.windows(2).all(|p| p[0] <= p[1]));
        let volts = VOLTAGES.map(|name| {
            let signal = doc["signals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["descriptor"]["canonicalName"] == name)
                .unwrap();
            let samples = signal["values"]["samples"].as_array().unwrap();
            assert_eq!(samples.len(), time.len(), "{name}");
            samples.iter().map(|v| v.as_f64().unwrap()).collect()
        });
        let mut events = BTreeMap::new();
        for trace in doc["payload"]["digitalTraces"].as_array().unwrap() {
            let name = trace["nodeName"].as_str().unwrap();
            // Skip internal copies behind the split testbench's converters.
            if name.contains('.') {
                continue;
            }
            let points: Vec<_> = trace["points"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    let value = match p["state"].as_str() {
                        Some("zero") => false,
                        Some("one") => true,
                        _ => panic!("unknown {name} state {p}"),
                    };
                    (p["time"].as_f64().unwrap() * 1e12, value)
                })
                .collect();
            assert_eq!(points[0].0, time[0], "{name} initial state");
            assert!(
                points
                    .windows(2)
                    .all(|p| p[0].0 < p[1].0 && p[0].1 != p[1].1),
                "{name} transitions"
            );
            assert!(
                events.insert(name.to_owned(), points).is_none(),
                "duplicate {name}"
            );
        }
        Self {
            time,
            volts,
            events,
        }
    }

    fn resume(&mut self, next: Self) {
        assert_eq!(self.time.last(), next.time.first());
        assert!((next.time[0] - 1_341_125.0).abs() <= TOL);
        self.time.extend_from_slice(&next.time[1..]);
        for (before, after) in self.volts.iter_mut().zip(next.volts) {
            assert!(
                (before.last().unwrap() - after[0]).abs() <= 1e-8,
                "voltage at resume"
            );
            before.extend_from_slice(&after[1..]);
        }
        assert_eq!(self.events.len(), next.events.len());
        for (name, after) in next.events {
            let before = self.events.get_mut(&name).unwrap();
            assert_eq!(before.last().unwrap().1, after[0].1, "{name} at resume");
            before.extend_from_slice(&after[1..]);
        }
    }

    fn state(&self, name: &str, ps: f64) -> bool {
        let trace = &self.events[name];
        trace[trace.partition_point(|p| p.0 <= ps) - 1].1
    }

    fn word(&self, ps: f64) -> u8 {
        BITS.iter()
            .fold(0, |word, bit| (word << 1) | u8::from(self.state(bit, ps)))
    }

    fn sample(&self, ps: f64) -> [f64; 4] {
        let j = self.time.partition_point(|t| *t <= ps);
        let i = j - 1;
        let f = (ps - self.time[i]) / (self.time[j] - self.time[i]);
        self.volts.each_ref().map(|v| v[i] + f * (v[j] - v[i]))
    }
}

#[derive(PartialEq, Eq, Copy, Clone)]
enum Drive {
    Ports,
    Split,
    Resume,
}

fn simulate(controller: &str, extension: &str, drive: Drive) -> Trace {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mixed-corpus/c04-sar8");
    let dir = common::test_dir("sar");
    let net = dir.join("net");
    fs::create_dir(&net).unwrap();
    fs::create_dir(dir.join("deck")).unwrap();
    for name in [
        "sar_ports.cir",
        "sar_full.cir",
        "caps_nominal.cir",
        "sar_analog.cir",
        "vin_codes.cir",
        "tb_sar.v",
        "cmp_va.va",
    ] {
        fs::copy(root.join("net").join(name), net.join(name)).unwrap();
    }
    let file = format!("sar8.{extension}");
    fs::write(net.join(&file), controller).unwrap();
    let variant = if drive == Drive::Split {
        "split"
    } else {
        "ports"
    };
    let deck = fs::read_to_string(root.join(format!("deck/{variant}.tran.cir"))).unwrap();
    fs::write(dir.join("deck/test.cir"), deck.replace("sar8.v", &file)).unwrap();
    let run = |out: &str, args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rspice"));
        let checkpoint = args.contains(&"--checkpoint");
        cmd.current_dir(&dir).arg("--isolated");
        if checkpoint {
            cmd.args(["--log-level", "debug"]);
        } else {
            cmd.arg("--quiet");
        }
        cmd.args([
            "run",
            "deck/test.cir",
            "--no-store",
            "-f",
            "json",
            "-o",
            out,
        ])
        .args(args);
        for signal in VOLTAGES {
            cmd.args(["--save", signal]);
        }
        let output = cmd.output().unwrap();
        common::passed(&output);
        if checkpoint {
            // Verify the solver really retried inside the in-flight conversion.
            // A retry at startup alone does not exercise this state.
            let log = String::from_utf8_lossy(&output.stderr);
            let retried = log.lines().any(|line| {
                line.split_once("Candidate truncation reject at t=")
                    .and_then(|(_, rest)| rest.split_once(','))
                    .and_then(|(time, _)| time.parse::<f64>().ok())
                    .is_some_and(|t| t > 1_000.5e-9 && t < 1_341.125e-9)
            });
            assert!(retried, "no rejected step during conversion 1");
        }
        Trace::read(&common::read_json(&dir.join(out)))
    };
    if drive == Drive::Resume {
        // Inside the fourth trial of conversion 1, away from any clock edge.
        let mut prefix = run(
            "first.json",
            &["--tran-stop", "1341.125n", "--checkpoint", "mid.chk"],
        );
        prefix.resume(run("last.json", &["--resume", "mid.chk"]));
        prefix
    } else {
        run("all.json", &[])
    }
}

// Return conversion index and signed errors in ps for the completion and
// paired interval. All other transitions and trial outcomes must be correct.
fn check(trace: &Trace, drive: Drive) -> Vec<(usize, i64, i64)> {
    let split = drive == Drive::Split;
    let first = if split { 50_000.0 } else { 500.0 };
    let stop = if split { 31_950_000.0 } else { 32_000_000.0 };
    assert_eq!(trace.time[0], 0.0);
    assert!((trace.time.last().unwrap() - stop).abs() <= TOL);
    let mut expected = BTreeMap::from([
        ("CLK", vec![0.0]),
        ("START", vec![0.0]),
        ("SAMP", vec![0.0]),
        ("EOC", vec![0.0]),
    ]);
    for name in BITS {
        expected.insert(name, vec![0.0]);
    }
    let mut last_word = 0;
    let mut set_word = |ps, word: u8| {
        for (i, name) in BITS.iter().enumerate() {
            if (last_word ^ word) & (128 >> i) != 0 {
                expected.get_mut(name).unwrap().push(ps);
            }
        }
        last_word = word;
    };
    for (k, &code) in CODES.iter().enumerate() {
        let start = first + k as f64 * 10.0 * CLOCK;
        let held = (f64::from(code) + 0.5) / 256.0;
        assert!(
            (trace.sample(start + 90_000.0)[3] - held).abs() < 1e-8,
            "input {k}"
        );
        let mut prefix = 0;
        for j in 0..8 {
            let trial = start + j as f64 * CLOCK;
            let bit = 128 >> j;
            let word = prefix | bit;
            let keep = word <= code;
            set_word(trial, word);
            // The 50 ohm switches drive at most 5.12 pF (0.256 ns).
            // Sample at 18 comparator time constants (100 kOhm * 50 fF).
            // A quarter LSB leaves half the mid-code margin at the comparator.
            let phase = trial + 90_000.0;
            let [top, cmp, probe, _] = trace.sample(phase);
            let ideal = f64::from(word) / 256.0 - held;
            assert!(
                (top - ideal).abs() <= 0.25 / 256.0,
                "DAC {k}/{j}: {top} vs {ideal}"
            );
            assert!((probe - f64::from(word)).abs() < 1e-6, "probe {k}/{j}");
            assert!(
                (cmp - if keep { 1.8 } else { 0.0 }).abs() <= 1e-3,
                "comparator {k}/{j}"
            );
            assert_eq!(trace.word(phase), word, "trial {k}/{j}");
            assert_eq!(trace.state("CMP", phase), keep, "comparator {k}/{j}");
            assert_eq!(
                trace.state("CMP", trial + CLOCK - 5.0),
                keep,
                "decision input {k}/{j}"
            );
            if keep {
                prefix = word;
            }
            assert_eq!(
                trace.word(trial + CLOCK + 10_000.0),
                prefix | (bit >> 1),
                "decision {k}/{j}"
            );
        }
        set_word(start + 8.0 * CLOCK, code);
        assert_eq!(trace.word(start + 9.0 * CLOCK - 5.0), code, "held code {k}");
    }
    for k in 0..CODES.len() {
        let base = k as f64 * 10.0 * CLOCK;
        let start = base + first;
        for j in 0..20 {
            let t = start + j as f64 * CLOCK / 2.0;
            if t <= stop {
                expected.get_mut("CLK").unwrap().push(t);
            }
        }
        if !split {
            expected
                .get_mut("START")
                .unwrap()
                .extend([base + 50_500.0, base + 949_500.0]);
        }
        let done = start + 9.0 * CLOCK;
        expected.get_mut("SAMP").unwrap().extend([start, done]);
        if k > 0 {
            expected.get_mut("EOC").unwrap().push(start);
        }
        expected.get_mut("EOC").unwrap().push(done);
    }
    assert_eq!(trace.events["SAMP"].len(), expected["SAMP"].len());
    let mut misses = Vec::new();
    for (name, times) in expected {
        let got = &trace.events[name];
        assert_eq!(
            got.len(),
            times.len(),
            "{name} initial state and transitions"
        );
        assert_eq!(
            got[0].1,
            matches!(name, "SAMP" | "START"),
            "{name} at startup"
        );
        for (i, (&(at, high), t)) in got.iter().zip(times).enumerate() {
            let delta = at - t;
            if name == "EOC" && high {
                let width_error = at - trace.events["SAMP"][i].0 - 9.0 * CLOCK;
                if delta.abs() > TOL || width_error.abs() > TOL {
                    misses.push((i / 2, delta.round() as i64, width_error.round() as i64));
                }
            } else {
                assert!(
                    delta.abs() <= TOL,
                    "{name} transition {i} off by {delta} ps"
                );
            }
        }
    }
    misses
}

fn on_schedule(controller: &str, extension: &str, drive: Drive) {
    let misses = check(&simulate(controller, extension, drive), drive);
    assert!(
        misses.is_empty(),
        "EOC errors (conversion, rise ps, interval ps) {misses:?}"
    );
}

#[test]
fn single_writer_preserves_the_positional_port_contract() {
    let dir = common::test_dir("ports");
    let compile = |file: &str, source: &str| {
        fs::write(dir.join(file), source).unwrap();
        let output_path = format!("{file}.json");
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args([
                "--isolated",
                "--quiet",
                "compile-va",
                file,
                "-o",
                &output_path,
            ])
            .output()
            .unwrap();
        common::passed(&output);
        common::read_json(&dir.join(output_path))
    };
    let original = compile("sar8.v", ORIGINAL);
    let sibling = compile("sar8.sv", SV);
    assert_eq!(sibling["model"], "sar8");
    assert_eq!(sibling["ports"].as_array().unwrap().len(), 13);
    assert_eq!(sibling["ports"], original["ports"]);
}

#[test]
#[ignore = "32 mixed SAR conversions"]
fn original_verilog() {
    on_schedule(ORIGINAL, "v", Drive::Ports);
}

#[test]
#[ignore = "32 mixed SAR conversions"]
fn ordinary_sv_always() {
    let ordinary = SV.replace("always_ff", "always");
    assert_ne!(ordinary, SV);
    on_schedule(&ordinary, "sv", Drive::Ports);
}

#[test]
#[ignore = "32 mixed SAR conversions"]
fn single_writer_always_ff() {
    on_schedule(SV, "sv", Drive::Ports);
}

#[test]
#[ignore = "32 mixed SAR conversions"]
fn split_testbench_phase() {
    on_schedule(SV, "sv", Drive::Split);
}

#[test]
#[ignore = "interrupt and resume 32 mixed SAR conversions"]
fn resume_mid_trial() {
    on_schedule(SV, "sv", Drive::Resume);
}

#[test]
#[ignore = "32 mixed SAR conversions"]
fn odd_codes_finish_ten_ns_late_despite_correct_first_interval_and_words() {
    let rise = "eoc <= 1'b1;";
    assert_eq!(ORIGINAL.matches(rise).count(), 1);
    let late = ORIGINAL.replace(rise, "if (b0) eoc <= #10 1'b1; else eoc <= 1'b1;");
    let misses = check(&simulate(&late, "v", Drive::Ports), Drive::Ports);
    assert_eq!(misses.len(), 16);
    let wanted: Vec<_> = CODES
        .iter()
        .enumerate()
        .filter(|(_, code)| *code & 1 == 1)
        .map(|(k, _)| (k, 10_000, 10_000))
        .collect();
    assert_eq!(misses, wanted);
}
