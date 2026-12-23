//! A phase counted in whole turns by a behavioural source,
//! `sin(2*pi*idtmod(f, 0, 1))`, in the periodic analyses, held to closed
//! forms: the Bessel sidebands of frequency modulation, the phase modulation
//! an open-loop VCO makes of a small signal, and the loop gain of a locked
//! loop.

use rspice_core::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::HbConfig;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::stb::{StbConfig, StbSweepType};
use rspice_core::constants::K_BOLTZMANN;
use rspice_core::engine::{Engine, HbAnalysisResult, PeriodicNoiseRequest, PeriodicNoiseSidebands};
use rspice_core::netlist::{
    FreqVariation, Netlist, PeriodicSourceSelector, PeriodicSweep, PxfCard,
};
use std::f64::consts::TAU;

const F0: f64 = 1e6;
const MAX_SIDEBAND: i32 = 2;

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("{error}\n{deck}"))
}

fn spectrum(hb: &HbAnalysisResult, name: &str) -> Vec<Complex64> {
    hb.result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} missing"))
        .coefficients
        .clone()
}

/// `J_n(x)` by its power series, for the small arguments here.
fn bessel(n: i32, x: f64) -> f64 {
    let order = n.unsigned_abs() as i32;
    let mut term = (0.5 * x).powi(order) / (1..=order).map(f64::from).product::<f64>();
    let mut sum = term;
    for k in 1..60 {
        term *= -(0.5 * x).powi(2) / (f64::from(k) * f64::from(k + order));
        sum += term;
    }
    if n < 0 && order % 2 == 1 { -sum } else { sum }
}

/// `sin(2π·idtmod(1 MHz + 150 kHz/V·sin(ωt), 0.1, 1))` at 100 kHz turns ten
/// times a period and swings by β = 1.5 rad: with the phase of its operating
/// point, 0.1 of a turn, held in the mean of its periodic part, it is
/// `sin(10ωt − β·cos ωt + 0.2π)`, whose harmonic `10 + n` is
/// `−j·(−j)^n·J_n(β)·e^{0.2πj}`. Forty harmonics leave out `J_30(1.5)`,
/// below 1e-36. The orbit is solved to 1e-10. Allowance: 1e-9 of the largest.
#[test]
fn a_behavioral_phase_turns_whole_times_a_period_with_its_bessel_sidebands() {
    const HARMONICS: usize = 40;
    let netlist = parse(
        "* fm inside the period\n\
         VM m 0 SIN(0 1 100k)\n\
         BV osc 0 V=sin(2*pi*idtmod(1meg+150k*V(m),0.1,1))\n\
         RL osc 0 1k\n.end\n",
    );
    let mut config = HbConfig::new(1e5).with_harmonics(HARMONICS);
    config.tolerance = 1e-10;
    let hb = Engine::default().run_hb(&netlist, config).unwrap();
    let actual = spectrum(&hb, "osc");
    let minus_j = Complex64::new(0.0, -1.0);
    let phase = Complex64::from_polar(1.0, 0.1 * TAU);
    let mut expected = vec![Complex64::new(0.0, 0.0); HARMONICS + 1];
    for n in -50..=50 {
        let w = minus_j * minus_j.powi(n) * bessel(n, 1.5) * phase;
        match 10 + n {
            0 => expected[0] += w.re,
            h if h.unsigned_abs() as usize > HARMONICS => {}
            h if h > 0 => expected[h as usize] += w,
            h => expected[h.unsigned_abs() as usize] += w.conj(),
        }
    }
    for (harmonic, (value, want)) in actual.iter().zip(&expected).enumerate() {
        assert!(
            (value - want).norm() <= 1e-9,
            "harmonic {harmonic} is {value}, the closed form {want}"
        );
    }
}

/// An open-loop VCO, `sin(2π·idtmod(1 MHz + kv·V(ctl), 0, 1))`, its control
/// behind 10 kΩ. A control `Re(X e^{jω_m t})` moves the phase by
/// `kv·X/(jω_m)` turns and the output by `2π cos(2πθ)` times that, so with
/// the carrier's fundamental `c_1` the output answers by `kv/(2 f_m)·c_1·X`
/// at sideband +1, `−kv/(2 f_m)·conj(c_1)·X` at sideband −1 and nothing
/// elsewhere. The resistor's thermal noise `4kTR` reaches sideband +1 from
/// its own offset and from two harmonics up:
/// `(kv/2)²·4kTR·(1/f_m² + 1/(f_m + 2f_0)²)`. Allowance: 1e-9 of the
/// transfer, 1e-6 of the noise, as for an `idt`.
#[test]
fn hb_small_signal_reads_a_behavioral_vcos_phase_modulation_in_closed_form() {
    let (kv, resistance) = (2.0e5, 1.0e4);
    let netlist = parse(
        "* open loop vco\n\
         VC c 0 DC 0 AC 1\nRN c ctl 10k\n\
         BV osc 0 V=sin(2*pi*idtmod(1meg+200k*V(ctl),0,1))\n\
         RL osc 0 1k noisy=0\n.end\n",
    );
    let engine = Engine::default();
    let hb = engine
        .run_hb(&netlist, HbConfig::new(F0).with_harmonics(4))
        .unwrap();
    let carrier = spectrum(&hb, "osc")[1];
    assert!(
        (carrier - Complex64::new(0.0, -1.0)).norm() <= 1e-9,
        "the carrier is {carrier}, sin(ωt) is −j"
    );
    let offsets = [0.13 * F0, 0.37 * F0];
    let pac = engine
        .run_pac_from_hb_with_abort(
            &netlist,
            PacConfig::new()
                .with_fundamental(F0)
                .with_sweep(offsets[0], offsets[1], 2)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(-MAX_SIDEBAND, MAX_SIDEBAND)
                .with_input_source("vc")
                .with_output_node("osc"),
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap();
    let pxf = engine
        .run_pxf_card_from_hb_with_abort(
            &netlist,
            &pxf_card(&offsets),
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap();
    let noise = engine
        .run_pnoise_from_hb_request_with_abort(
            &netlist,
            &noise_request(&offsets),
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap();
    for (index, &offset) in offsets.iter().enumerate() {
        let gain = kv / (2.0 * offset);
        let upper = carrier * gain;
        for sideband in -MAX_SIDEBAND..=MAX_SIDEBAND {
            let actual = pac
                .result
                .conversion_matrix
                .get(index, sideband, 0)
                .expect("sideband present");
            let reference = match sideband {
                1 => upper,
                -1 => -carrier.conj() * gain,
                _ => Complex64::new(0.0, 0.0),
            };
            assert!(
                (actual - reference).norm() <= 1e-9 * upper.norm(),
                "PAC at {offset} Hz, sideband {sideband}: {actual} against {reference}"
            );
        }
        let point = pxf.points[index].transfer;
        assert!(
            (point - upper).norm() <= 1e-9 * upper.norm(),
            "PXF at {offset} Hz: {point} against {upper}"
        );
        let expected = (0.5 * kv).powi(2)
            * 4.0
            * K_BOLTZMANN
            * 300.15
            * resistance
            * (offset.powi(-2) + (offset + 2.0 * F0).powi(-2));
        assert!(
            (noise.output_noise[index] - expected).abs() <= 1e-6 * expected,
            "noise at {offset} Hz: {} against {expected}",
            noise.output_noise[index]
        );
    }
}

fn pxf_card(offsets: &[f64; 2]) -> PxfCard {
    PxfCard {
        sweep: PeriodicSweep {
            variation: FreqVariation::Lin,
            points: 2,
            start_freq: offsets[0],
            stop_freq: offsets[1],
        },
        input_source: "vc".into(),
        input_sideband: 0,
        output_node: "osc".into(),
        output_ref: None,
        output_sideband: 1,
        max_sideband: MAX_SIDEBAND,
        reltol: 1e-9,
        abstol: 1e-15,
        source: PeriodicSourceSelector::Preceding,
    }
}

fn noise_request(offsets: &[f64]) -> PeriodicNoiseRequest<'_> {
    PeriodicNoiseRequest {
        sampling: None,
        offsets,
        output_node: "osc",
        output_ref: None,
        input_source: None,
        max_sideband: MAX_SIDEBAND,
        sidebands: PeriodicNoiseSidebands {
            input: 0,
            output: 1,
        },
    }
}

/// Two sources that each count the same phase, as an oscillator with
/// quadrature outputs is written, in a loop locked to a quadrature reference:
/// the detector gives `−sin(2πφ)`, `φ = θ − f_ref·t`, which 10 kΩ and 2 nF
/// filter into the control. Locked, nothing ripples and the control sits at
/// `(f_ref − f_0)/kv = 0.25 V`, to the closure of a phase row over `kv·T`:
/// `reltol` of its peak, under two turns, plus the voltage `abstol`.
/// Linearized, the loop is time-invariant and its gain at the probe is
/// `2π·cos(2πφ)·kv·H(jω)/(jω)`, `H` the RC pole, to 1e-9.
#[test]
fn two_copies_of_a_phase_lock_a_quadrature_loop() {
    let netlist = parse(
        "* quadrature loop\n\
         VR rs 0 SIN(0 1 100k)\nVQ rc 0 SIN(0 1 100k 0 0 90)\n\
         BS s 0 V=sin(2*pi*idtmod(95k+20k*V(ctl),0,1))\n\
         BC c 0 V=cos(2*pi*idtmod(95k+20k*V(ctl),0,1))\n\
         RS s 0 1k\nRC c 0 1k\n\
         BD pd 0 V=-(V(s)*V(rc)-V(c)*V(rs))\n\
         RL pd f 10k\nCL f 0 2n\nVPROBE f ctl 0\n.end\n",
    );
    let engine = Engine::default();
    let fundamental = 1e5;
    let hb = engine
        .run_hb(&netlist, HbConfig::new(fundamental).with_harmonics(8))
        .unwrap();
    let control = spectrum(&hb, "ctl");
    let (sine, cosine) = (spectrum(&hb, "s")[1], spectrum(&hb, "c")[1]);
    let closure = (1e-6 * 2.0 + 1e-6) / (20.0e3 / fundamental);
    assert!(
        (control[0].re - 0.25).abs() <= closure,
        "the control is {} V, not 0.25 V to {closure:e}",
        control[0].re
    );
    for (harmonic, ripple) in control.iter().enumerate().skip(1) {
        assert!(ripple.norm() <= closure, "harmonic {harmonic}: {ripple}");
    }
    // The copies stay one phase: a quarter turn apart.
    assert!(
        (cosine - Complex64::new(0.0, 1.0) * sine).norm() <= 1e-9,
        "{cosine} is not a quarter turn from {sine}"
    );
    // `sin(ωt + 2πφ)` has `c_1 = −j e^{j2πφ}`.
    let error_phase = Complex64::new(0.0, 1.0) * sine / sine.norm();
    let result = engine
        .run_stb_from_hb_with_abort(
            &netlist,
            StbConfig::new()
                .with_sweep(1.0e3, 40.0e3, 5)
                .with_sweep_type(StbSweepType::Decade)
                .with_probe("vprobe"),
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap();
    for (&offset, &gain) in result.frequencies.iter().zip(&result.loop_gains) {
        let omega = TAU * offset;
        let expected = TAU * error_phase.re * 20.0e3
            / (Complex64::new(0.0, omega) * Complex64::new(1.0, omega * 10.0e3 * 2.0e-9));
        assert!(
            (gain - expected).norm() <= 1e-9 * expected.norm(),
            "the loop gain at {offset} Hz is {gain}, the closed form {expected}"
        );
    }
}

/// A phase that makes 10.4 turns in a period cannot repeat, and one the
/// circuit sees jump at its wrap has no spectrum: both are refused by the
/// name of the source.
#[test]
fn hb_refuses_a_behavioral_phase_that_has_no_periodic_orbit() {
    let refusal = |phase: &str| {
        let netlist = parse(&format!(
            "* refused\nBV osc 0 V={phase}\nRL osc 0 1k\n.end\n"
        ));
        Engine::default()
            .run_hb(&netlist, HbConfig::new(1e5).with_harmonics(16))
            .map(drop)
            .expect_err(phase)
            .to_string()
    };
    let fraction = refusal("sin(2*pi*idtmod(1.04meg,0,1))");
    assert!(
        fraction.contains(
            "idtmod in 'BV' turns 10.4 times in one period of the 100 kHz fundamental, so its \
             phase cannot repeat at that fundamental. Choose a fundamental whose period holds \
             a whole number of its turns."
        ),
        "{fraction}"
    );
    let sawtooth = refusal("idtmod(1meg,0.25,1)");
    assert!(
        sawtooth.contains("'BV'") && sawtooth.contains("such as sin(2*pi*idtmod("),
        "{sawtooth}"
    );
}
