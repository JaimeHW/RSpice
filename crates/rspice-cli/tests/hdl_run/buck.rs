//! C6 sampled buck. Run with `cargo test -p rspice-cli --test hdl_run -- buck --ignored`.
use super::{Path, Value, common, fs, run_logged};
use std::fmt::Write;

const TICK: i64 = 31_250; // ps
const PERIOD: i64 = 64 * TICK;
const PS: f64 = 1e12;
const EDGE_TOL: f64 = 1.0 + 1e-6; // C6's 1 ps budget plus seconds conversion roundoff
const ADC: &str = include_str!("../fixtures/cli_release/buck_adc.vams");
const CTRL: &str = include_str!("../fixtures/cli_release/buck_sv.sv");

// The decision log gives time, code, integrator, duty, fractional remainder,
// carry, and pulse width. Derive them from the stimulus, never from a gate.
type Decision = [i64; 7];

fn decisions(samples: &[f64]) -> Vec<Decision> {
    let (mut integrator, mut remainder) = (0_i64, 0_i64);
    samples
        .iter()
        .enumerate()
        .map(|(index, &volts)| {
            let k = index as i64;
            let code = (volts * 512.0).round().clamp(0.0, 1023.0) as i64;
            let reference = (16 * (k + 1)).min(922);
            integrator = (integrator + reference - code).clamp(0, 65535);
            let duty = integrator >> 6;
            remainder += duty & 15;
            let carry = remainder >> 4;
            remainder &= 15;
            let ticks = if volts > 2.2 {
                1
            } else {
                ((duty >> 4) + carry).clamp(1, 58)
            };
            [
                k * PERIOD + TICK,
                code,
                integrator,
                duty,
                remainder,
                carry,
                ticks,
            ]
        })
        .collect()
}

fn corpus() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mixed-corpus/c06-buck")
}

// Present the requested level well before each sample. The optional excursion
// at 3 ns distinguishes the tick-0 sample from a direct read at tick 1.
fn replay(samples: &[f64], excursion: bool) -> String {
    let mut stage = format!(
        "Rhs ghs 0 1k\nRls gls 0 1k\n.param vcc=5\nVin vout 0 PWL(0 {}",
        samples[0]
    );
    if excursion {
        stage.push_str(" 1n 0 3n 1 200n 1 210n 0");
    }
    for (k, pair) in samples.windows(2).enumerate() {
        if pair[0] != pair[1] {
            let end = 2000 * (k + 1);
            write!(
                stage,
                "\n+ {}n {} {}n {}",
                end - 300,
                pair[0],
                end - 200,
                pair[1]
            )
            .unwrap();
        }
    }
    stage.push(')');
    stage
}

#[derive(PartialEq, Clone, Copy)]
enum Circuit {
    Direct,
    Original,
    Split,
    ShiftGates,
    LateSample,
}

fn simulate(circuit: Circuit, open: Option<(&[f64], bool)>) -> (Value, Vec<Decision>) {
    let dir = common::test_dir("buck");
    let net = dir.join("net");
    let deck = dir.join("deck");
    fs::create_dir(&net).unwrap();
    fs::create_dir(&deck).unwrap();
    let variant = if circuit == Circuit::Direct {
        "vdig"
    } else {
        "vams"
    };
    let mut source = fs::read_to_string(corpus().join(format!("deck/{variant}.tran.cir"))).unwrap();
    if let Some((samples, excursion)) = open {
        let shift = if circuit == Circuit::ShiftGates {
            TICK
        } else {
            0
        };
        let end = PERIOD * samples.len() as i64 + shift;
        source = source.replace(".tran 50n 0.8m", &format!(".tran 50n {end}p"));
        fs::write(net.join("stage.cir"), replay(samples, excursion)).unwrap();
    } else {
        fs::copy(corpus().join("net/stage.cir"), net.join("stage.cir")).unwrap();
    }
    if matches!(circuit, Circuit::Original | Circuit::Direct) {
        let name = if circuit == Circuit::Direct {
            "buck_ctrl.vams"
        } else {
            "buck_ctrl_ams.vams"
        };
        fs::copy(corpus().join("net").join(name), net.join(name)).unwrap();
    } else {
        source = source
            .replace(
                "buck_ctrl_ams.vams\"",
                "buck_adc.vams\"\n.hdl \"../net/buck_sv.sv\"",
            )
            .replace(
                "xctrl vout ghs gls buck_ctrl",
                "xadc vout sample limit buck_adc\nxctrl sample limit ghs gls buck_sv",
            )
            .replace(".esave ", ".esave sample limit ");
        let adc = if circuit == Circuit::LateSample {
            ADC.replace("timer(0,", "timer(10e-9,")
        } else {
            ADC.to_owned()
        };
        let ctrl = if circuit == Circuit::ShiftGates {
            CTRL.replace("forever begin", "#(TICK); forever begin")
        } else {
            CTRL.to_owned()
        };
        fs::write(net.join("buck_adc.vams"), adc).unwrap();
        fs::write(net.join("buck_sv.sv"), ctrl).unwrap();
    }
    fs::write(deck.join("test.cir"), source).unwrap();
    let mut args = vec!["--timeout", "195", "--save", "v(vout)"];
    if open.is_none() {
        args.extend(["--save", "v(gstep)", "--save", "i(lbuck)"]);
    }
    let (doc, log) = run_logged(&deck, &args, "buck.json");
    let rows = log
        .lines()
        .filter_map(|line| line.strip_prefix("BUCK "))
        .map(|line| {
            let values: Vec<i64> = line
                .split_whitespace()
                .map(|x| x.parse().unwrap())
                .collect();
            values.try_into().unwrap()
        })
        .collect();
    (doc, rows)
}

fn points<'a>(doc: &'a Value, kind: &str, name: &str) -> &'a [Value] {
    let mut matches = doc["payload"][kind]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["nodeName"] == name);
    let trace = matches.next().unwrap_or_else(|| panic!("missing {name}"));
    assert!(matches.next().is_none(), "duplicate {name}");
    trace["points"].as_array().unwrap()
}

fn check_samples(doc: &Value, samples: &[f64]) {
    let held = points(doc, "realTraces", "SAMPLE");
    let limit = points(doc, "realTraces", "LIMIT");
    for trace in [held, limit] {
        assert_eq!(trace[0]["time"].as_f64(), Some(0.0));
        assert!(
            trace
                .windows(2)
                .all(|w| w[0]["time"].as_f64().unwrap() < w[1]["time"].as_f64().unwrap())
        );
    }
    for p in held {
        let time = p["time"].as_f64().unwrap() * PS;
        assert!(
            (time - (time / PERIOD as f64).round() * PERIOD as f64).abs() <= EDGE_TOL,
            "off-phase sample at {time} ps"
        );
    }
    for (index, &expected) in samples.iter().enumerate() {
        let tick = (index as i64 * PERIOD + TICK) as f64;
        let at = |trace: &[Value]| {
            let n = trace.partition_point(|p| p["time"].as_f64().unwrap() * PS <= tick);
            trace[n - 1]["value"].as_f64().unwrap()
        };
        assert!((at(held) - expected).abs() < 1e-8, "sample {index}");
        assert_eq!(
            at(limit),
            if expected > 2.2 { 1.0 } else { 0.0 },
            "absdelta {index}"
        );
    }
}

// Keep the relative checks even for the mutant. Both dead times still pass
// when the two complete trains move together by one tick.
fn gate_errors(doc: &Value, expected: &[Decision], origin_ps: i64) -> usize {
    let read = |name| {
        let p = points(doc, "digitalTraces", name);
        assert_eq!(p.len(), 2 * expected.len() + 1, "{name}");
        assert_eq!(p[0]["time"].as_f64(), Some(0.0));
        p.iter()
            .enumerate()
            .map(|(i, point)| {
                assert_eq!(
                    point["state"],
                    if i % 2 == 0 { "zero" } else { "one" },
                    "{name} edge {i}"
                );
                point["time"].as_f64().unwrap() * PS
            })
            .collect::<Vec<_>>()
    };
    let high = read("XCTRL.HS__EVENT_0");
    let low = read("XCTRL.LS__EVENT_0");
    let mut errors = 0;
    for (k, state) in expected.iter().enumerate() {
        let d = state[6];
        let start = 2 * k + 1;
        let (a, b, c, e) = (high[start], high[start + 1], low[start], low[start + 1]);
        assert!(a < b && b < c && c < e, "overlap at {k}");
        let dead = (2 * TICK) as f64;
        assert!((c - b - dead).abs() <= EDGE_TOL);
        if k > 0 {
            assert!((a - low[start - 1] - dead).abs() <= EDGE_TOL);
            assert!((a - high[start - 2] - PERIOD as f64).abs() <= EDGE_TOL);
        }
        for (actual, offset) in [(a, 2), (b, 2 + d), (c, 4 + d), (e, 64)] {
            let ps = (origin_ps + k as i64 * PERIOD + offset * TICK) as f64;
            errors += usize::from((actual - ps).abs() > EDGE_TOL);
        }
    }
    errors
}

#[test]
#[ignore = "C6 mixed open-loop stimulus and two live fault injections"]
fn fixed_adc_clips_rounds_dithers_and_rejects_absolute_phase_faults() {
    let mut input = vec![0.0, -0.25, 2.0, 0.5 / 512.0, 1.5 / 512.0, 1023.5 / 512.0];
    input.resize(136, 0.0);
    input.extend([2.5, 2.1, 1.7, 1.8]);
    let expected = decisions(&input);
    assert_eq!(expected[2][2], 0);
    assert_eq!(expected[135][2], 65535);
    assert_eq!(expected[136][6], 1); // overvoltage cuts the saturated duty
    assert_eq!(expected[137][6], 58);
    let (doc, rows) = simulate(Circuit::Split, Some((&input, true)));
    check_samples(&doc, &input);
    assert_eq!(rows, expected);
    assert_eq!(gate_errors(&doc, &expected, 0), 0);

    let (shifted, late_rows) = simulate(Circuit::ShiftGates, Some((&input, true)));
    assert_eq!(late_rows.len(), expected.len());
    for (got, want) in late_rows.iter().zip(&expected) {
        assert_eq!(&got[1..], &want[1..]);
        assert_eq!(got[0], want[0] + TICK);
    }
    assert_eq!(gate_errors(&shifted, &expected, 0), 4 * input.len());
    assert_eq!(gate_errors(&shifted, &expected, TICK), 0);
    let (late, rows) = simulate(Circuit::LateSample, Some((&input[..6], true)));
    assert_eq!(rows[0][1], 512);
    assert_ne!(rows[0][1], expected[0][1]);
    let sampled = points(&late, "realTraces", "SAMPLE");
    assert!(
        sampled
            .iter()
            .any(|p| (p["time"].as_f64().unwrap() * PS - 10_000.0).abs() <= EDGE_TOL)
    );
}

type Wave = Vec<(f64, f64)>; // seconds, value

fn wave(doc: &Value, signal: &str) -> Wave {
    let time = doc["axes"][0]["values"]["values"].as_array().unwrap();
    let channel = doc["signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["descriptor"]["canonicalName"] == signal)
        .unwrap();
    let samples = channel["values"]["samples"].as_array().unwrap();
    assert_eq!(time.len(), samples.len());
    let result: Wave = time
        .iter()
        .zip(samples)
        .map(|(x, y)| (x.as_f64().unwrap(), y.as_f64().unwrap()))
        .collect();
    assert!(result.windows(2).all(|w| w[0].0 <= w[1].0));
    assert_eq!(result[0].0, 0.0);
    assert!((result.last().unwrap().0 - 800e-6).abs() < 1e-15);
    result
}

// Integrate clipped straight segments; the solver samples nonuniformly.
fn mean(wave: &Wave, start_us: f64, end_us: f64) -> f64 {
    let (start, end) = (start_us * 1e-6, end_us * 1e-6);
    let mut area = 0.0;
    for w in wave.windows(2) {
        let ((t, y), (u, z)) = (w[0], w[1]);
        let (left, right) = (start.max(t), end.min(u));
        if left < right {
            area += (right - left) * (y + ((left + right) * 0.5 - t) / (u - t) * (z - y));
        }
    }
    area / (end - start)
}

fn check_power(doc: &Value, reference: &Wave, phase_ps: i64) -> Vec<f64> {
    let (v, i) = (wave(doc, "v(vout)"), wave(doc, "i(lbuck)"));
    let target = 922.0 / 512.0;
    for (a, b) in [(400.0, 500.0), (750.0, 800.0)] {
        assert!(
            (mean(&v, a, b) - target).abs() <= 0.006,
            "regulation {a}..{b} us"
        );
    }
    assert!((mean(&i, 400.0, 500.0) - target / 2.0).abs() <= 0.003);
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for &(t, y) in &i {
        if (400e-6..=500e-6).contains(&t) {
            lo = lo.min(y);
            hi = hi.max(y);
        }
    }
    // C6's 25-tick current rise and half a tick's dither, ±3.5%.
    let ripple = ((5.0 - target - 0.04 * target / 2.0) * 25.0 + 2.5) * 31.25e-9 / 22e-6;
    assert!(
        ((hi - lo) / ripple - 1.0).abs() <= 0.035,
        "current ripple {}",
        hi - lo
    );
    for (t, step) in wave(doc, "v(gstep)") {
        assert!((step - ((t - 500e-6) / 10e-9).clamp(0.0, 1.0)).abs() < 1e-7);
    }
    // Include startup, the original O2 envelope windows and recovery.
    for us in [
        0.0, 50.0, 100.0, 150.0, 200.0, 300.0, 500.0, 510.0, 530.0, 560.0, 620.0, 700.0,
    ] {
        let delta = mean(&v, us, us + 2.0) - mean(reference, us, us + 2.0);
        assert!(
            delta.abs() <= 0.005,
            "vout at {us} us differs from O2 by {delta} V"
        );
    }
    (0..400)
        .map(|k| {
            let t = (k * PERIOD + phase_ps) as f64 / PS;
            let idx = v.partition_point(|&(x, _)| x < t - 1e-15);
            assert!(
                (v[idx].0 - t).abs() < 1e-15,
                "missing sampled voltage at {t}"
            );
            v[idx].1
        })
        .collect()
}

fn oracle(variant: &str) -> Wave {
    let path = corpus().join(format!("ref/{variant}.tran.O2.out"));
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()))
        .map(|line| {
            let mut fields = line.split_whitespace().skip(1);
            (
                fields.next().unwrap().parse().unwrap(),
                fields.next().unwrap().parse().unwrap(),
            )
        })
        .collect()
}

#[test]
#[ignore = "C6 direct sampling reads V(fb) at tick 1"]
fn direct_control_has_its_own_sampling_phase() {
    let (doc, _) = simulate(Circuit::Direct, None);
    let samples = check_power(&doc, &oracle("vdig"), TICK);
    assert_eq!(gate_errors(&doc, &decisions(&samples), 0), 0);
}

#[test]
#[ignore = "C6 original and split open replay, then loaded 800 us transient"]
fn replay_captured_adc_codes_before_closing_the_split_loop() {
    let reference = oracle("vams");
    let (original, _) = simulate(Circuit::Original, None);
    let samples = check_power(&original, &reference, 0);
    let expected = decisions(&samples);
    assert_eq!(gate_errors(&original, &expected, 0), 0);
    let codes: Vec<_> = expected.iter().map(|row| row[1] as f64 / 512.0).collect();
    for circuit in [Circuit::Original, Circuit::Split] {
        let (open, rows) = simulate(circuit, Some((&codes, false)));
        assert_eq!(gate_errors(&open, &expected, 0), 0);
        if circuit == Circuit::Split {
            check_samples(&open, &codes);
            assert_eq!(rows, expected);
        }
    }
    // Adaptive time steps can move a sample across a rounding boundary.
    // Derive the closed decisions again from this run's independent V(fb).
    let (closed, rows) = simulate(Circuit::Split, None);
    let measured = check_power(&closed, &reference, 0);
    check_samples(&closed, &measured);
    let expected = decisions(&measured);
    assert_eq!(rows, expected);
    assert_eq!(gate_errors(&closed, &expected, 0), 0);
}
