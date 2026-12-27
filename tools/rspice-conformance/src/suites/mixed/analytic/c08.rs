//! C8 — abstraction ladder.
//!
//! One unity-gain low-pass, f0 = 10 kHz, Q = 1/√2, driven by `net/tb_c8.vams`:
//! 0 V, a 0.6 V step at 20 µs, then from 200 µs one period of a 2 kHz sine
//! (0.5 ± 0.3 V) updated every microsecond, then 0.5 V from 700 µs. The
//! quantizer is clamp(⌊16·v⌋, 0, 15), sampled at each rise of a 100 kHz clock
//! (5 µs + k·10 µs) and registered, so the code read at a rise is the one
//! sampled at the rise before. The SV rung also checks the post-update code
//! on a fixed schedule independent of any observed clock edges.
//!
//! Rungs (a) `tr` and (b) `va` are the continuous filter; rung (c) `wr` is
//! its bilinear transform at 1 MHz, updated at 0.5 µs + n·1 µs, and rung (d)
//! `sv` is the same biquad on SystemVerilog real nettype nets.

use std::sync::LazyLock;

use num_complex::Complex64;

use super::{Context, Registry, complex, points, values};
use crate::suites::mixed::case::Observation;
use crate::suites::mixed::compare::{Expected, Verdict};
use crate::suites::mixed::measure::{Measured, evaluate, event_trace};
use crate::suites::perturb;

pub const REGISTRY: Registry = &[
    ("ovs", ovs),
    ("codes", codes),
    ("sv_plateaus", sv_plateaus),
    ("ach", ach),
    ("sh", sh),
];

const F0: f64 = 1e4;
const STEP_AT: f64 = 20e-6;
const STEP_LEVEL: f64 = 0.6;
const SINE_START: f64 = 200e-6;
const SINE_SAMPLES: usize = 500;
const UPDATE: f64 = 1e-6;
const SINE_COS: f64 = 0.999_921_044_203_816_1;
const SINE_SIN: f64 = 0.012_566_039_883_352_606;
const CLOCK_PERIOD: f64 = 10e-6;
const BQ_OFFSET: f64 = 0.5e-6;
const US_PS: usize = 1_000_000;
const SAMPLES: usize = 700;
const RISES: usize = SAMPLES / 10;

fn omega0() -> f64 {
    2.0 * std::f64::consts::PI * F0
}

/// The testbench's staircase: (start time, level) for every segment.
fn stimulus() -> Vec<(f64, f64)> {
    let mut segments = vec![(0.0, 0.0), (STEP_AT, STEP_LEVEL)];
    let (mut s, mut c) = (0.0f64, 1.0f64);
    for n in 0..SINE_SAMPLES {
        segments.push((SINE_START + n as f64 * UPDATE, 0.5 + 0.3 * s));
        let next = s * SINE_COS + c * SINE_SIN;
        c = c * SINE_COS - s * SINE_SIN;
        s = next;
    }
    segments.push((SINE_START + SINE_SAMPLES as f64 * UPDATE, 0.5));
    segments
}

/// The continuous filter's output at `time`, propagated exactly through the
/// piecewise-constant stimulus (state x = [v, v']; ζ = 1/√2).
fn continuous_output(segments: &[(f64, f64)], time: f64) -> f64 {
    let w0 = omega0();
    let sigma = w0 / std::f64::consts::SQRT_2;
    let wd = w0 / std::f64::consts::SQRT_2;
    let propagate = |state: [f64; 2], input: f64, dt: f64| -> [f64; 2] {
        let (e, cs, sn) = ((-sigma * dt).exp(), (wd * dt).cos(), (wd * dt).sin());
        let (x0, x1) = (state[0] - input, state[1]);
        [
            input + e * ((cs + sigma / wd * sn) * x0 + sn / wd * x1),
            e * (-(w0 * w0) / wd * sn * x0 + (cs - sigma / wd * sn) * x1),
        ]
    };
    let mut state = [0.0, 0.0];
    let mut at = 0.0;
    let mut input = 0.0;
    for (start, level) in segments {
        if *start > time {
            break;
        }
        state = propagate(state, input, start - at);
        at = *start;
        input = *level;
    }
    propagate(state, input, time - at)[0]
}

/// Held outputs at 0.5 µs + n µs through the 700 µs stop. Derive the
/// bilinear coefficients and use a direct sine independently of the HDL's
/// literals and rotation recurrence. Compute the sequence once for all
/// measurements, including the overshoot and pre-strobe checks.
static BIQUAD: LazyLock<[f64; SAMPLES]> = LazyLock::new(|| {
    let p = std::f64::consts::PI * F0 * UPDATE;
    let d = std::f64::consts::SQRT_2 * p;
    let norm = 1.0 / (1.0 + d + p * p);
    let b = p * p * norm;
    let a1 = 2.0 * (p * p - 1.0) * norm;
    let a2 = (1.0 - d + p * p) * norm;
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    std::array::from_fn(|n| {
        let x = match n {
            0..20 => 0.0,
            20..200 => STEP_LEVEL,
            _ => 0.5 + 0.3 * (std::f64::consts::TAU * (n - 200) as f64 / SINE_SAMPLES as f64).sin(),
        };
        let y0 = b * (x + 2.0 * x1 + x2) - a1 * y1 - a2 * y2;
        x2 = x1;
        x1 = x;
        y2 = y1;
        y1 = y0;
        y0
    })
});

/// Whether the rung is the sampled biquad rather than the continuous filter.
fn discrete(variant: &str) -> bool {
    matches!(variant, "wr" | "sv")
}

fn output(variant: &str, segments: &[(f64, f64)], time: f64) -> f64 {
    if discrete(variant) {
        if time < BQ_OFFSET {
            return 0.0;
        }
        // Round to the deck's tick before locating a sample boundary.
        let n = ((time * 1e12).round() as usize).saturating_sub(US_PS / 2) / US_PS;
        BIQUAD[n.min(SAMPLES - 1)]
    } else {
        continuous_output(segments, time)
    }
}

/// −(peak after the step): 0.6·(1 + e^−π) for the continuous filter; the
/// biquad's largest held sample for `wr` and `sv`.
fn ovs(context: &Context<'_>) -> Result<Expected, String> {
    let [start, stop] = context
        .quantity
        .measure
        .window
        .ok_or("c08::ovs needs the quantity's window")?;
    let peak = if discrete(context.variant) {
        BIQUAD
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(n, y)| {
                (start..=stop)
                    .contains(&(BQ_OFFSET + n as f64 * UPDATE))
                    .then_some(y)
            })
            .fold(f64::NEG_INFINITY, f64::max)
    } else {
        STEP_LEVEL * (1.0 + (-std::f64::consts::PI).exp())
    };
    Ok(values(vec![-peak]))
}

/// Decision guard per rung, in LSB: a sample whose ideal value lies this
/// close to a threshold may take either neighbouring code.
fn guard(variant: &str) -> f64 {
    match variant {
        // Op-amp follower error (≈ 3 mV at 0.6 V, gate leakage through
        // R1 + R2) and comparator offsets.
        "tr" => 1.0 / 8.0,
        _ => 1.0 / 32.0,
    }
}

/// One code per strobe rise RSpice delivered: the code of the sample taken
/// at the rise before (0 before the first). Within the rung's guard of a
/// threshold, the code RSpice reports is accepted when it is one of the two
/// codes that meet there.
fn codes(context: &Context<'_>) -> Result<Expected, String> {
    let spec = &context.quantity.measure;
    let strobe = spec
        .strobe
        .as_ref()
        .ok_or("c08::codes needs the quantity's strobe")?
        .to_ascii_lowercase();
    let trace = context
        .rspice
        .events
        .get(&strobe)
        .ok_or_else(|| format!("c08::codes: strobe {strobe} is absent"))?;
    let rises: Vec<f64> = trace
        .windows(2)
        .filter(|pair| pair[0].1 != "1" && pair[1].1 == "1")
        .map(|pair| pair[1].0)
        .collect();
    let reported = match evaluate(spec, context.variant, context.rspice) {
        Ok(Measured::Values(values)) => values,
        _ => Vec::new(),
    };
    let segments = if discrete(context.variant) {
        Vec::new()
    } else {
        stimulus()
    };
    let band = guard(context.variant);
    let expected = rises
        .iter()
        .enumerate()
        .map(|(index, rise)| {
            if index == 0 || rise - rises[index - 1] > 1.5 * CLOCK_PERIOD {
                return 0.0;
            }
            let scaled = 16.0 * output(context.variant, &segments, rises[index - 1]);
            let code = scaled.floor().clamp(0.0, 15.0);
            let nearest = scaled.round();
            let ambiguous = (scaled - nearest).abs() < band && (1.0..=15.0).contains(&nearest);
            match reported.get(index) {
                Some(seen) if ambiguous && (*seen == nearest || *seen == nearest - 1.0) => *seen,
                _ => code,
            }
        })
        .collect();
    Ok(values(expected))
}

/// The electrical output a quarter microsecond into each held sample.
fn sv_plateaus(_: &Context<'_>) -> Result<Expected, String> {
    Ok(values(BIQUAD.to_vec()))
}

/// Compare in deck ticks. Allow only the roundoff from transporting seconds
/// as f64, including at the terminal edge (700 million picoseconds).
fn at_tick(time: f64, ps: usize) -> bool {
    (time * 1e12 - ps as f64).abs() < 1e-5
}

pub(in crate::suites::mixed) fn sv_clock(obs: &Observation) -> Result<Verdict, String> {
    let clock = event_trace(obs, "clk").map_err(|e| e.to_string())?;
    for i in 0..=2 * RISES {
        let ps = i * 5 * US_PS;
        let bit = if i % 2 == 0 { "0" } else { "1" };
        let Some((t, value)) = clock.get(i) else {
            return Ok(Verdict::fail(format!(
                "CLK missing edges (rising {}, falling {}), first missing {bit} at {ps} ps",
                RISES - i / 2,
                RISES - i.saturating_sub(1) / 2
            )));
        };
        let actual = perturb::actual(*t);
        if !at_tick(actual, ps) || value != bit {
            return Ok(Verdict::fail(format!(
                "CLK event {i}: {value} at {actual:e} s, expected {bit} at {ps} ps"
            )));
        }
    }
    if clock.len() != 1 + 2 * RISES {
        return Ok(Verdict::fail("extra CLK event after the terminal fall"));
    }
    Ok(Verdict::pass(
        0.0,
        "70 CLK rises and falls on schedule".into(),
    ))
}

pub(in crate::suites::mixed) fn sv_biquad(obs: &Observation, abs: f64) -> Result<Verdict, String> {
    let trace = event_trace(obs, "xbq.y__event").map_err(|e| e.to_string())?;
    // The first 20 zero evaluations produce no changes after startup.
    let updates = BIQUAD
        .iter()
        .enumerate()
        .skip(20)
        .map(|(n, &y)| (n * US_PS + US_PS / 2, y));
    let expected = std::iter::once((0, 0.0)).chain(updates);
    if trace.len() != SAMPLES - 20 + 1 {
        return Ok(Verdict::fail(format!(
            "biquad: {} events, expected startup and 680 changes",
            trace.len()
        )));
    }
    let mut worst = 0.0_f64;
    let mut displaced = 0;
    let mut first_shift = None;
    for ((time, raw), (ps, y)) in trace.iter().zip(expected) {
        if !at_tick(*time, ps) {
            displaced += 1;
            first_shift.get_or_insert((*time, ps));
        }
        let actual = perturb::actual(
            raw.parse::<f64>()
                .map_err(|_| format!("invalid biquad value {raw}"))?,
        );
        let error = (actual - y).abs();
        if !error.is_finite() || error > abs {
            return Ok(Verdict::fail(format!(
                "biquad at {ps} ps: {actual:e}, expected {y:e} ± {abs:e}"
            )));
        }
        worst = worst.max(error);
    }
    if let Some((time, ps)) = first_shift {
        return Ok(Verdict::fail(format!(
            "{displaced} displaced biquad events, first at {time:e} s, expected {ps} ps"
        )));
    }
    Ok(Verdict::pass(
        if abs > 0.0 { worst / abs } else { 0.0 },
        format!("680 biquad updates on schedule, maximum error {worst:e} V"),
    ))
}

/// The clock is checked separately. Read each registered word one nanosecond
/// after its prescribed update and check every bit held until the next rise.
pub(in crate::suites::mixed) fn sv_codes(obs: &Observation) -> Result<Verdict, String> {
    let mut words = [0_u8; RISES];
    for bit in ["q3", "q2", "q1", "q0"] {
        let trace = event_trace(obs, bit).map_err(|e| e.to_string())?;
        let mut events = trace.iter().peekable();
        if !matches!(events.next(), Some((0.0, value)) if value == "0") {
            return Ok(Verdict::fail(format!("{bit} must start at 0")));
        }
        let mut state = 0;
        for (k, word) in words.iter_mut().enumerate() {
            let rise = (5 + 10 * k) * US_PS;
            if let Some((t, value)) =
                events.next_if(|(time, _)| time * 1e12 <= (rise + 1000) as f64)
            {
                if !at_tick(*t, rise) || !matches!((state, value.as_str()), (0, "1") | (1, "0")) {
                    return Ok(Verdict::fail(format!(
                        "invalid {bit} change to {value} at {t:e} s, expected a toggle at {rise} ps"
                    )));
                }
                state ^= 1;
            }
            *word = (*word << 1) | state;
        }
        if let Some((t, _)) = events.next() {
            return Ok(Verdict::fail(format!(
                "unexpected {bit} change at {t:e} s during final hold"
            )));
        }
    }
    for (k, word) in words.iter().enumerate() {
        let scaled = 16.0 * BIQUAD[10 * k + 4];
        let nearest = scaled.round();
        let code = scaled.floor().clamp(0.0, 15.0);
        let (lo, hi) = if (1.0..=15.0).contains(&nearest) && (scaled - nearest).abs() < guard("sv")
        {
            (nearest - 1.0, nearest)
        } else {
            (code, code)
        };
        let actual = perturb::actual(f64::from(*word));
        if actual != lo && actual != hi {
            let ps = (5 + 10 * k) * US_PS + 1000;
            return Ok(Verdict::fail(format!(
                "Q at {ps} ps: {actual}, expected {lo}..={hi}"
            )));
        }
    }
    Ok(Verdict::pass(
        0.0,
        "70 post-update codes and final hold".into(),
    ))
}

/// H(jω) = 1/(1 − (f/f0)² + j·√2·f/f0).
fn ach(context: &Context<'_>) -> Result<Expected, String> {
    let expected = points(context.quantity)?
        .into_iter()
        .map(|frequency| {
            let ratio = frequency / F0;
            Complex64::new(1.0, 0.0)
                / Complex64::new(1.0 - ratio * ratio, std::f64::consts::SQRT_2 * ratio)
        })
        .collect();
    Ok(complex(expected))
}

/// Rung `sh` (net/sh_slew.va): the input ramp, its sampling timer and the
/// output's slew rate.
const SH_RAMP: f64 = 0.1e6;
const SH_FIRST: f64 = 0.5e-6;
const SH_PERIOD: f64 = 1e-6;
const SH_RATE: f64 = 1e6;

/// The `sh` output at `time`: zero until the first sample, then from each
/// sample instant t_k a slew at 1 V/µs from the previous sample s_{k−1} up to
/// s_k = 0.1 V/µs · t_k (the input rises, so every slew rises).
fn sh_output(time: f64) -> f64 {
    if time < SH_FIRST {
        return 0.0;
    }
    let k = ((time - SH_FIRST) / SH_PERIOD).floor();
    let instant = SH_FIRST + k * SH_PERIOD;
    let previous = if k >= 1.0 {
        SH_RAMP * (instant - SH_PERIOD)
    } else {
        0.0
    };
    (previous + SH_RATE * (time - instant)).min(SH_RAMP * instant)
}

/// Rung `sh` at the quantity's sample times.
fn sh(context: &Context<'_>) -> Result<Expected, String> {
    let grid = context
        .quantity
        .measure
        .times
        .ok_or("c08::sh needs the sample time grid")?;
    Ok(values(grid.times().into_iter().map(sh_output).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suites::mixed::{corpus_root, design::Design, dispatch::retained_outputs};

    #[test]
    fn sv_transient_retains_each_required_observable() {
        let design = Design::load(&corpus_root().join("c08-ladder")).unwrap();
        let (signals, nets) = retained_outputs(&design, "sv", "tran");
        assert!(signals.iter().any(|s| s == "v(out)"));
        for net in ["clk", "xbq.y__event", "q3", "q2", "q1", "q0"] {
            assert!(nets.iter().any(|n| n == net), "missing {net}");
        }
        let checks: Vec<_> = design
            .quantities_for("sv", "tran")
            .filter(|q| q.oracle == "O6")
            .filter_map(|q| q.expect.as_deref())
            .collect();
        for name in [
            "ovs",
            "codes",
            "sv_clock",
            "sv_biquad",
            "sv_codes",
            "sv_plateaus",
        ] {
            assert!(
                checks.contains(&format!("c08::{name}").as_str()),
                "missing {name}"
            );
        }
    }

    #[test]
    fn sv_counts_unchanged_writes_even_when_the_event_trace_is_identical() {
        use crate::suites::mixed::dispatch::{CaseRequest, run_case};
        use std::{fs, time::Duration};

        // Keep the shipped circuit free of instrumentation. The adjacent
        // effects witness control flow even when a write leaves Q unchanged.
        let mut design = Design::load(&corpus_root().join("c08-ladder")).unwrap();
        let src = design.dir.join("net");
        let tmp = tempfile::tempdir().unwrap();
        let net = tmp.path().join("net");
        fs::create_dir(&net).unwrap();
        fs::create_dir(tmp.path().join("deck")).unwrap();
        fs::copy(src.join("tb_c8.vams"), net.join("tb_c8.vams")).unwrap();
        let deck = fs::read_to_string(design.deck_path("sv", "tran")).unwrap();
        let filter = fs::read_to_string(src.join("biquad_sv.sv")).unwrap();
        fs::write(
            net.join("biquad_sv.sv"),
            filter.replace("y1 = y0;", r#"y1 = y0; $info("filter");"#),
        )
        .unwrap();
        let quant = fs::read_to_string(src.join("quant4.vams")).unwrap();
        let write = "{q3, q2, q1, q0} = code;";
        let traced = format!(r#"{write} $info("write");"#);
        design.dir = tmp.path().to_owned();
        let run = |source: &str, update: &str| {
            fs::write(design.deck_path("sv", "tran"), source).unwrap();
            fs::write(net.join("quant4.vams"), quant.replace(write, update)).unwrap();
            let mut result = run_case(&CaseRequest {
                design: &design,
                variant: "sv",
                analysis: "tran",
                o5: false,
                budget: Duration::from_secs(150),
                worker: None,
            });
            assert_eq!(result.outcome, "completed", "{:?}", result.error);
            result.results.pop().unwrap()
        };
        let times = |obs: &Observation, file: &str| {
            obs.hdl_checks
                .iter()
                .filter(|r| r.severity == "info" && r.site.starts_with(file))
                .map(|r| (r.at * 1e12).round() as usize)
                .collect::<Vec<_>>()
        };
        let control = run(&deck, &traced);
        assert_eq!(
            times(&control, "biquad_sv.sv:"),
            (0..SAMPLES)
                .map(|i| i * US_PS + US_PS / 2)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            times(&control, "quant4.vams:"),
            (0..RISES).map(|i| (5 + 10 * i) * US_PS).collect::<Vec<_>>()
        );

        // The first rise re-registers zero. Drop or repeat just this write
        // and simulate the first period to avoid two more full transients.
        let short = deck.replace("0.7m", "10u");
        for repeats in [0, 2] {
            let changed = run(&short, &traced.repeat(repeats));
            assert_eq!(times(&changed, "quant4.vams:"), vec![5 * US_PS; repeats]);
            for (name, trace) in &control.events {
                let stop = trace.partition_point(|(t, _)| *t <= 10e-6);
                assert_eq!(changed.events[name], trace[..stop], "{name}");
            }
        }
    }

    #[test]
    fn sv_clock_includes_the_last_rise_and_fall() {
        let mut obs = Observation::default();
        let clock: Vec<_> = (0..=140)
            .map(|i| (i as f64 * 5e-6, (i % 2).to_string()))
            .collect();
        obs.events.insert("clk".into(), clock.clone());
        assert!(sv_clock(&obs).unwrap().pass);
        obs.events.get_mut("clk").unwrap()[2].0 += 1e-12;
        assert!(!sv_clock(&obs).unwrap().pass);
        for (count, message) in [
            (140, "rising 0, falling 1"),
            (139, "rising 1, falling 1"),
            (5, "rising 68, falling 68"),
        ] {
            obs.events.insert("clk".into(), clock[..count].to_vec());
            let result = sv_clock(&obs).unwrap();
            assert!(
                !result.pass && result.detail.contains(message),
                "{result:?}"
            );
        }
    }

    #[test]
    fn sv_biquad_rejects_the_right_values_at_the_wrong_times() {
        assert!((BIQUAD[20] - 5.664_504_686_373_293e-4).abs() < 1e-14);
        assert!((BIQUAD[694] - 0.393_862_880_177_326_7).abs() < 1e-12);
        let mut obs = Observation::default();
        let trace = obs.events.entry("xbq.y__event".into()).or_default();
        trace.push((0.0, "0".into()));
        trace.extend((20..700).map(|n| ((n as f64 + 0.5) * 1e-6, BIQUAD[n].to_string())));
        assert!(sv_biquad(&obs, 1e-10).unwrap().pass);
        for (t, _) in obs
            .events
            .get_mut("xbq.y__event")
            .unwrap()
            .iter_mut()
            .skip(1)
        {
            *t += 250e-9;
        }
        let result = sv_biquad(&obs, 1e-10).unwrap();
        assert!(
            !result.pass && result.detail.contains("680 displaced"),
            "{result:?}"
        );
        obs.events.get_mut("xbq.y__event").unwrap()[1].1 = "NaN".into();
        let bad = sv_biquad(&obs, 1e-10).unwrap();
        assert!(!bad.pass && bad.detail.contains("NaN"), "{bad:?}");
    }

    #[test]
    fn sv_codes_check_held_bits_and_the_last_write_without_relying_on_clock_edges() {
        // Ideal codes, with the other allowed code (10) at the 85 µs threshold.
        let codes = "00025789aa9999999999999999aabbccccccccccbbaa99877665544333333333344556";
        let mut obs = Observation::default();
        let mut previous = 0;
        for bit in 0..4 {
            obs.events
                .insert(format!("q{bit}"), vec![(0.0, "0".into())]);
        }
        for (k, code) in codes.chars().enumerate() {
            let word = code.to_digit(16).unwrap();
            for bit in 0..4 {
                if (word ^ previous) & (1 << bit) != 0 {
                    let t = (5 + 10 * k) as f64 * 1e-6;
                    obs.events
                        .get_mut(&format!("q{bit}"))
                        .unwrap()
                        .push((t, ((word >> bit) & 1).to_string()));
                }
            }
            previous = word;
        }
        let good = sv_codes(&obs).unwrap();
        assert!(good.pass, "{good:?}");
        obs.events.get_mut("q0").unwrap().push((699e-6, "1".into()));
        assert!(sv_codes(&obs).unwrap().detail.contains("final hold"));
        // Drop the last registered write, leaving Q=5 instead of 6.
        for trace in obs.events.values_mut() {
            trace.retain(|(t, _)| *t < 694e-6);
        }
        let result = sv_codes(&obs).unwrap();
        assert!(
            !result.pass && result.detail.contains("695001000 ps: 5"),
            "{result:?}"
        );
    }

    #[test]
    fn the_sample_and_hold_slews_from_each_sample_instant() {
        // At 1.5 µs the output still holds the 0.5 µs sample, 0.05 V; 50 ns
        // later it is halfway to 0.15 V, and by 2 µs it holds it.
        assert!((sh_output(1.5e-6) - 0.05).abs() < 1e-12);
        assert!((sh_output(1.55e-6) - 0.1).abs() < 1e-12);
        assert!((sh_output(2.0e-6) - 0.15).abs() < 1e-12);
        assert!((sh_output(0.55e-6) - 0.05).abs() < 1e-12);
        assert_eq!(sh_output(0.4e-6), 0.0);
    }

    #[test]
    fn step_overshoot_and_settling_match_the_design() {
        let segments = stimulus();
        // Peak 4.32 % over 0.6 V at 70.7 µs after the step.
        let peak = continuous_output(&segments, STEP_AT + 70.71e-6);
        assert!(
            (peak - STEP_LEVEL * (1.0 + (-std::f64::consts::PI).exp())).abs() < 1e-6,
            "{peak}"
        );
        // 170 µs after the step the ringing envelope is √2·e^(−ω0·170µs/√2)
        // of the step (σ = ωd at ζ = 1/√2).
        let residual = std::f64::consts::SQRT_2
            * STEP_LEVEL
            * (-std::f64::consts::FRAC_1_SQRT_2 * omega0() * 170e-6).exp();
        let settled = continuous_output(&segments, 190e-6);
        assert!((settled - 0.6).abs() < residual, "{settled}");
        // The bilinear biquad has unity DC gain and the same overshoot to 0.1 %.
        let held = BIQUAD[189];
        assert!((held - 0.6).abs() < 1.1 * residual, "{held}");
        let discrete_peak = BIQUAD[40..150]
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        assert!((discrete_peak - peak).abs() < 1e-3, "{discrete_peak}");
        // |H(2 kHz)| = 0.99920, −16.42°.
        let h =
            Complex64::new(1.0, 0.0) / Complex64::new(1.0 - 0.04, std::f64::consts::SQRT_2 * 0.2);
        assert!((h.norm() - 0.99920).abs() < 1e-5);
        assert!((h.arg().to_degrees() + 16.42).abs() < 0.01);
    }
}
