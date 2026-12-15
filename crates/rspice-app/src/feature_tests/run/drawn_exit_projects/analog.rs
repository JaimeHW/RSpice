//! Independent analogue checks through the same manual deck controller as Run.
//! The reference decks are usable without an external simulator on the test host.

use super::{RUN_LIMIT, SimulationRun, SimulationRunLifecycle, corpus, run_manual_batch_at_within};

fn solve(name: &str, source: &str) -> SimulationRun {
    run_manual_batch_at_within(
        source,
        &corpus(&format!("../gui-reference/{name}")),
        SimulationRunLifecycle::Completed,
        RUN_LIMIT,
    )
}

fn envelope(actual: f64, expected: f64, absolute: f64, relative: f64, at: f64, name: &str) {
    let allowance = absolute + relative * expected.abs();
    assert!(
        (actual - expected).abs() <= allowance,
        "{name} at {at} gave {actual}, expected {expected} within {allowance}"
    );
}

#[test]
fn passive_filter_and_loaded_amplifier_keep_the_complex_transfer_function() {
    let source = include_str!("../../../../../../tests/gui-reference/loaded-amplifier.cir");
    let run = solve("loaded-amplifier.cir", source);
    for name in ["V(b)", "V(out)"] {
        let (wave, complex) = run
            .analyses
            .iter()
            .flat_map(|analysis| &analysis.waveforms)
            .filter_map(|w| Some((w, w.complex.as_ref()?)))
            .find(|(_, c)| c.source_name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("missing complex response for {name}"));
        assert_eq!(wave.x.len(), 51);
        assert_eq!(wave.x.len(), complex.real.len());
        assert_eq!(wave.x.len(), complex.imag.len());
        for (i, hz) in wave.x.samples(..).enumerate() {
            envelope(
                hz,
                10f64.powf(1.0 + i as f64 / 10.0),
                0.0,
                1e-10,
                hz,
                "frequency",
            );
            let w = std::f64::consts::TAU * hz;
            // H_b = 1/(1+jwR1C1). The dependent source isolates that
            // stage. Its load contributes a second pole and a DC divider.
            let a = w * 1e-4;
            let (gain, re, im) = if name == "V(b)" {
                (1.0, 1.0, a)
            } else {
                let b = w * 1e-7;
                (-10.0, 1.1 - a * b, b + 1.1 * a)
            };
            let scale = gain / (re * re + im * im);
            let (expected_re, expected_im) = (scale * re, -scale * im);
            let real = complex.real.sample(i).unwrap();
            let imag = complex.imag.sample(i).unwrap();
            let err = (real - expected_re).hypot(imag - expected_im);
            assert!(
                err <= 2e-8 + 1e-6 * expected_re.hypot(expected_im),
                "{name} at {hz} Hz gave ({real},{imag}), expected ({expected_re},{expected_im})"
            );
        }
    }
}

#[test]
fn device_sweeps_match_independent_dc_curves_at_three_temperatures() {
    // Generated 2026-12-15 using QSPICE64.exe (SHA-256
    // df2c88afaf5b390476ab8d2fe24720170760c9ef5cb857980250e5191f1b8dbf).
    // Run device-sweep.cir with .temp set to 0, 27 and 75 in that order.
    // For every .qraw bias point, export V(nd), V(nb), V(nc) and V(nm)
    // from the binary doubles at 12 significant digits. Retain the bias
    // in volts. LTspice independently cross-checked all 219 points.
    const CURVES: &str = include_str!("../../../../../../tests/gui-reference/device-sweep.csv");
    const DECK: &str = include_str!("../../../../../../tests/gui-reference/device-sweep.cir");
    let mut rows = CURVES.lines().skip(1);
    for temperature in [0, 27, 75] {
        let source = DECK.replace(".temp 27", &format!(".temp {temperature}"));
        let run = solve("device-sweep.cir", &source);
        let curves = ["nd", "nb", "nc", "nm"].map(|name| (name, super::trace(&run, name)));
        for (_, (axis, values)) in &curves {
            assert_eq!(axis.len(), 73);
            assert_eq!(values.len(), 73);
        }
        for i in 0..73 {
            let mut fields = rows.next().unwrap().split(',');
            assert_eq!(fields.next().unwrap().parse::<i32>().unwrap(), temperature);
            let bias = fields.next().unwrap().parse::<f64>().unwrap();
            for (name, (axis, values)) in &curves {
                let expected = fields.next().unwrap().parse::<f64>().unwrap();
                envelope(axis[i], bias, 1e-12, 0.0, bias, "bias");
                envelope(values[i], expected, 2e-4, 2e-3, bias, name);
            }
            assert!(fields.next().is_none());
        }
    }
    assert!(rows.next().is_none());
}

/// Integral of the unit step response of a series RLC at the capacitor.
fn rlc_area(t: f64) -> f64 {
    let alpha = 10.0 / (2.0 * 100e-6);
    let omega_sq = 1.0_f64 / (100e-6 * 100e-9);
    let wd = (omega_sq - alpha * alpha).sqrt();
    let (sin, cos) = (wd * t).sin_cos();
    t - (2.0 * alpha + (-alpha * t).exp() * ((wd - alpha * alpha / wd) * sin - 2.0 * alpha * cos))
        / omega_sq
}

/// Integral of the step response of two loaded RC sections. The transfer
/// denominator is 1 + s(R1 C1 + (R1+R2) C2) + s² R1 R2 C1 C2.
fn stiff_area(t: f64) -> f64 {
    let sum = 100.0 * 1e-12 + 10100.0 * 100e-12;
    let product = 100.0_f64 * 1e4 * 1e-12 * 100e-12;
    let slow = (sum + (sum * sum - 4.0 * product).sqrt()) / 2.0;
    let fast = product / slow;
    t + (slow * slow * (-t / slow).exp_m1() - fast * fast * (-t / fast).exp_m1()) / (slow - fast)
}

/// A finite linear voltage edge averages the step response over its width.
fn edge(area: fn(f64) -> f64, time: f64, width: f64) -> f64 {
    (area(time.max(0.0)) - area((time - width).max(0.0))) / width
}

fn verify_transient(
    name: &str,
    source: &str,
    stop: f64,
    absolute: f64,
    exact: fn(f64) -> f64,
) -> f64 {
    let run = solve(name, source);
    let (x, y) = super::trace(&run, "out");
    assert_eq!(x.len(), y.len());
    assert!(x.windows(2).all(|w| w[0] <= w[1]));
    envelope(x[0], 0.0, 1e-15, 0.0, 0.0, "start");
    envelope(*x.last().unwrap(), stop, 1e-15, 0.0, stop, "stop");
    let mut peak = 0.0_f64;
    let mut left = 0;
    for i in 0..=10_000 {
        let time = stop * f64::from(i) / 10_000.0;
        while left + 1 < x.len() && x[left + 1] <= time {
            left += 1;
        }
        let value = if left + 1 == x.len() {
            y[left]
        } else {
            y[left] + (time - x[left]) / (x[left + 1] - x[left]) * (y[left + 1] - y[left])
        };
        let expected = exact(time);
        envelope(value, expected, absolute, 1e-3, time, name);
        peak = peak.max((value - expected).abs());
    }
    peak
}

#[test]
fn rlc_ringing_converges_towards_the_finite_ramp_solution() {
    const DECK: &str = include_str!("../../../../../../tests/gui-reference/damped-rlc.cir");
    let check = |source| {
        verify_transient("damped-rlc.cir", source, 60e-6, 5e-4, |time| {
            edge(rlc_area, time - 1e-6, 10e-9)
        })
    };
    let coarse = check(DECK);
    let fine = check(&DECK.replace("20n", "5n"));
    assert!(fine < coarse, "RLC peak error {coarse} increased to {fine}");
}

#[test]
fn stiff_pulses_follow_both_poles_through_switching() {
    const DECK: &str = include_str!("../../../../../../tests/gui-reference/stiff-pulse.cir");
    for deck in [DECK, &DECK.replace("2n", "0.25n")] {
        verify_transient("stiff-pulse.cir", deck, 2e-6, 2e-4, |time| {
            (0..4)
                .map(|n| {
                    let t = time - f64::from(n) * 600e-9;
                    edge(stiff_area, t - 100e-9, 1e-9) - edge(stiff_area, t - 401e-9, 1e-9)
                })
                .sum()
        });
    }
}
