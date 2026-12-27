//! C4 — 8-bit SAR ADC.
//!
//! The staircase converts the mid-code inputs `(S_k + 0.5)/256 V` (Vref 1 V),
//! so each code is exactly `S_k`. The comparator is `gm = 1 mS`,
//! `ro = 100 kΩ`, `co = 50 fF` (gain 100, pole 31.83 MHz); at the held
//! D-A state the top plate is grounded through the top switch's 50 Ω.

use num_complex::Complex64;

use super::{Context, Registry, complex, points, values};
use crate::suites::mixed::case::Observation;
use crate::suites::mixed::compare::{Expected, Verdict};
use crate::suites::mixed::measure::event_trace;
use crate::suites::perturb;

pub const REGISTRY: Registry = &[
    ("codes", codes),
    ("tconv", tconv),
    ("known", known),
    ("vec", vec),
    ("acc", acc),
    ("nz", nz),
    ("mon", mon),
];

/// The staircase's codes, in conversion order (`net/vin_codes.cir`).
pub const STAIRCASE: [u8; 32] = [
    0, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 127, 128, 129, 144, 170, 191, 200, 233, 250, 254, 255,
    64, 63, 32, 31, 16, 15, 7, 6, 4, 192,
];

/// The clock period (`net/sar_ports.cir`).
const CLOCK_PERIOD: f64 = 100e-9;
/// Clocks from samp's fall (clock 0) to eoc's rise (clock 9), both on
/// posedges (`net/sar8.v`).
const CONVERSION_CLOCKS: f64 = 9.0;

const GM: f64 = 1e-3;
const RO: f64 = 100e3;
const CO: f64 = 50e-15;
const RON_TOP: f64 = 50.0;
/// Boltzmann's constant (exact, SI 2019) and the corpus temperature.
const BOLTZMANN: f64 = 1.380_649e-23;
const TEMPERATURE: f64 = 300.15;

fn pole() -> f64 {
    1.0 / (2.0 * std::f64::consts::PI * RO * CO)
}

/// Every mid-code input converts to its own code.
fn codes(_: &Context<'_>) -> Result<Expected, String> {
    Ok(values(
        STAIRCASE.iter().map(|code| f64::from(*code)).collect(),
    ))
}

/// One conversion, samp's fall to eoc's rise: nine clock periods, 900 ns.
fn tconv(_: &Context<'_>) -> Result<Expected, String> {
    Ok(values(vec![CONVERSION_CLOCKS * CLOCK_PERIOD]))
}

/// Drive the reference DAC from the known input code. Before each
/// comparison the trial bit is high and all less significant bits are low.
fn trial(code: u8, step: usize) -> u8 {
    if step == 8 {
        return code;
    }
    let bit = 0x80 >> step;
    (code & !(bit | (bit - 1))) | bit
}

pub(in crate::suites::mixed) fn trial_words(obs: &Observation) -> Result<Verdict, String> {
    let mut bits = ["b7", "b6", "b5", "b4", "b3", "b2", "b1", "b0"]
        .map(|name| {
            event_trace(obs, name)
                .map(|trace| trace.as_slice())
                .map_err(|e| e.to_string())
        })
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    for (k, code) in STAIRCASE.into_iter().enumerate() {
        for step in 0..=8 {
            let sample = (k * 1_000_000 + step * 100_000 + 50_500) as f64 * 1e-12;
            let mut word = 0_u8;
            for trace in &mut bits {
                while trace.len() > 1 && trace[1].0 <= sample {
                    *trace = &trace[1..];
                }
                let Some((t, level)) = trace.first() else {
                    return Ok(Verdict::fail("missing SAR bit data"));
                };
                if !t.is_finite() || *t > sample || !matches!(level.as_str(), "0" | "1") {
                    return Ok(Verdict::fail(format!(
                        "unknown SAR bit at conversion {k}, step {step}"
                    )));
                }
                word = (word << 1) | u8::from(level == "1");
            }
            let expected = trial(code, step);
            if perturb::actual(f64::from(word)) != f64::from(expected) {
                return Ok(Verdict::fail(format!(
                    "conversion {k}, step {step}: DAC word {word}, expected {expected}"
                )));
            }
        }
    }
    Ok(Verdict::pass(
        0.0,
        "256 SAR trials and 32 settled results".into(),
    ))
}

/// The .measure sees only conversion zero. A shifted conversion can also
/// keep the right interval, so derive both edge grids from sar_ports.cir.
pub(in crate::suites::mixed) fn port_edges(
    obs: &Observation,
    tolerance: f64,
) -> Result<Verdict, String> {
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Err("port_edges needs a positive timing tolerance".into());
    }
    let samp = event_trace(obs, "samp").map_err(|e| e.to_string())?;
    let eoc = event_trace(obs, "eoc").map_err(|e| e.to_string())?;
    for (name, trace, initial, count) in [
        ("samp", samp, "1", 2 * STAIRCASE.len() + 1),
        ("eoc", eoc, "0", 2 * STAIRCASE.len()),
    ] {
        if trace.len() != count
            || trace[0].0 != 0.0
            || trace[0].1 != initial
            || trace
                .iter()
                .any(|(t, v)| !t.is_finite() || !matches!(v.as_str(), "0" | "1"))
            || trace
                .windows(2)
                .any(|pair| pair[0].0 >= pair[1].0 || pair[0].1 == pair[1].1)
        {
            return Ok(Verdict::fail(format!(
                "{name}: expected {count} alternating samples starting at {initial} at time zero"
            )));
        }
    }
    let mut misses = [0; 3];
    let mut first = None;
    let mut worst = 0.0_f64;
    for k in 0..STAIRCASE.len() {
        let fall = perturb::actual(samp[2 * k + 1].0);
        let rise = perturb::actual(eoc[2 * k + 1].0);
        let start = 0.5e-9 + k as f64 * 1e-6;
        let width = CONVERSION_CLOCKS * CLOCK_PERIOD;
        for (index, (label, delta)) in [
            ("samp fall", fall - start),
            ("eoc rise", rise - (start + width)),
            ("interval", rise - fall - width),
        ]
        .into_iter()
        .enumerate()
        {
            worst = worst.max(delta.abs());
            // Bound the roundoff of seconds subtraction at the last edge.
            if delta.abs() > tolerance + 4.0 * f64::EPSILON * (start + width) {
                misses[index] += 1;
                first.get_or_insert((k, label, delta));
            }
        }
    }
    if let Some((k, label, delta)) = first {
        return Ok(Verdict::fail(format!(
            "{} samp falls, {} eoc rises, {} intervals outside tolerance. First at conversion {k}, {label} {:+.3} ps",
            misses[0],
            misses[1],
            misses[2],
            delta * 1e12
        )));
    }
    Ok(Verdict::pass(
        (worst / tolerance).min(1.0),
        "32 absolute sample and completion pairs on schedule".into(),
    ))
}

/// `b7` is driven from sar8's initial block onward (`net/sar8.v`), so the
/// check that it is never X or Z reports no violation.
fn known(_: &Context<'_>) -> Result<Expected, String> {
    Ok(values(vec![0.0]))
}

/// `net/c04.vec` expects `S_k` on b7..b0 after conversion k, which is the
/// code the register ends it with ([`codes`]), so its checks report no
/// violation.
fn vec(_: &Context<'_>) -> Result<Expected, String> {
    Ok(values(vec![0.0]))
}

/// `v(xcmp.o1)/v(cref) = gm·ro/(1 + jf/fp)`: cref drives inn; the top plate
/// (inp) is grounded and draws nothing from the comparator.
fn acc(context: &Context<'_>) -> Result<Expected, String> {
    let gain = GM * RO;
    Ok(complex(
        points(context.quantity)?
            .into_iter()
            .map(|frequency| Complex64::new(gain, 0.0) / Complex64::new(1.0, frequency / pole()))
            .collect(),
    ))
}

/// `S(f) = 4kT·(ro + (gm·ro)²·Ron_top)/(1 + (f/fp)²)`: ro's own noise and the
/// top switch's thermal noise amplified by the comparator, both through its
/// pole.
fn nz(context: &Context<'_>) -> Result<Expected, String> {
    let four_kt = 4.0 * BOLTZMANN * TEMPERATURE;
    let white = four_kt * (RO + (GM * RO).powi(2) * RON_TOP);
    Ok(values(
        points(context.quantity)?
            .into_iter()
            .map(|frequency| white / (1.0 + (frequency / pole()).powi(2)))
            .collect(),
    ))
}

/// Variant `mon` (deck/mon.tran.cir): the comparator's input
/// 0.1 + 0.5·sin(2π·10 MHz·t), which falls through 0 first at
/// (π + asin(0.2))/ω and then once a period; the output rises through vcc/2
/// there, a few ns later through the 5 ns pole.
const MON_FREQUENCY: f64 = 10e6;
const MON_OFFSET_OVER_AMPLITUDE: f64 = 0.1 / 0.5;

/// The comparator output's rises up to `time`.
fn mon_rises(time: f64) -> f64 {
    let omega = 2.0 * std::f64::consts::PI * MON_FREQUENCY;
    let first = (std::f64::consts::PI + MON_OFFSET_OVER_AMPLITUDE.asin()) / omega;
    if time < first {
        0.0
    } else {
        ((time - first) * MON_FREQUENCY).floor() + 1.0
    }
}

/// `mon`'s two counters at the quantity's sample times: both count every
/// rise once.
fn mon(context: &Context<'_>) -> Result<Expected, String> {
    let grid = context
        .quantity
        .measure
        .times
        .ok_or("c04::mon needs the sample time grid")?;
    Ok(values(grid.times().into_iter().map(mon_rises).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sar_reference_retains_only_the_decided_prefix() {
        let values: Vec<_> = (0..=8).map(|step| trial(0xa5, step)).collect();
        assert_eq!(
            values,
            [0x80, 0xc0, 0xa0, 0xb0, 0xa8, 0xa4, 0xa6, 0xa5, 0xa5]
        );
    }

    #[test]
    fn absolute_timing_detects_late_odd_codes_and_common_mode_shifts() {
        let mut obs = Observation::default();
        let mut samp = vec![(0.0, "1".into())];
        let mut eoc = vec![(0.0, "0".into())];
        for k in 0..32 {
            let start = (k * 1_000_000 + 500) as f64 * 1e-12;
            let done = start + 900e-9;
            samp.extend([(start, "0".into()), (done, "1".into())]);
            if k != 0 {
                eoc.push((start, "0".into()));
            }
            eoc.push((done, "1".into()));
        }
        obs.events.insert("samp".into(), samp);
        obs.events.insert("eoc".into(), eoc);
        let check = |obs: &Observation| port_edges(obs, 2e-12).unwrap();
        assert!(check(&obs).pass);
        let mut late = obs.clone();
        for (k, code) in STAIRCASE.iter().enumerate() {
            if code & 1 == 1 {
                late.events.get_mut("eoc").unwrap()[2 * k + 1].0 += 10e-9;
            }
        }
        let result = check(&late);
        assert!(
            !result.pass
                && result.detail.contains("16 eoc rises")
                && result.detail.contains("+10000.000 ps"),
            "{result:?}"
        );
        for trace in obs.events.values_mut() {
            for (time, _) in trace.iter_mut().skip(1) {
                *time += 1e-9;
            }
        }
        let result = check(&obs);
        assert!(
            !result.pass && result.detail.contains("32 eoc rises, 0 intervals"),
            "{result:?}"
        );
        let eoc = obs.events.get_mut("eoc").unwrap();
        eoc.pop();
        assert!(!check(&obs).pass);
    }

    #[test]
    fn the_monitor_counts_ten_rises_a_microsecond() {
        assert_eq!(mon_rises(50e-9), 0.0);
        assert_eq!(mon_rises(60e-9), 1.0);
        assert_eq!(mon_rises(1.005e-6), 10.0);
        assert_eq!(mon_rises(10.005e-6), 100.0);
    }

    #[test]
    fn comparator_constants_match_the_design() {
        assert!((pole() - 31.83e6).abs() < 0.01e6, "{}", pole());
        let four_kt = 4.0 * BOLTZMANN * TEMPERATURE;
        let white = four_kt * (RO + (GM * RO).powi(2) * RON_TOP);
        assert!((white - 9.944e-15).abs() < 0.002e-15, "{white}");
        // Every staircase code is distinct from its neighbours and in range.
        assert!(STAIRCASE.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(STAIRCASE.len(), 32);
    }
}
