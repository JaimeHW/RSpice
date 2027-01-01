//! A phase counted in whole turns by a behavioural source,
//! `sin(2*pi*idtmod(f, 0, 1))`, in the periodic analyses, held to closed
//! forms: the Bessel sidebands of frequency modulation, the phase modulation
//! an open-loop VCO makes of a small signal, and the loop gain of a locked
//! loop.

use rspice_core::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::stb::{StbConfig, StbSweepType};
use rspice_core::analysis::{HbConfig, PssConfig};
use rspice_core::constants::K_BOLTZMANN;
use rspice_core::engine::{
    Engine, HbAnalysisResult, HbOperatingPoint, PeriodicNoiseRequest, PeriodicNoiseSidebands,
    PssOperatingPoint, QpssConfig,
};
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

fn pss(netlist: &Netlist, config: PssConfig) -> Result<PssOperatingPoint, String> {
    Engine::default()
        .run_pss_operating_point_with_abort(netlist, config, &NoAbort)
        .map_err(|error| error.to_string())
}

/// The samples of `name` over the period, each with its time.
fn waveform(orbit: &PssOperatingPoint, name: &str) -> Vec<(f64, f64)> {
    let result = &orbit.analysis().result;
    let row = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} missing"));
    result
        .time
        .iter()
        .copied()
        .zip(result.waveforms[row].values.iter().copied())
        .collect()
}

/// The orbit a small signal is solved about.
enum Orbit<'a> {
    Hb(&'a HbOperatingPoint),
    Pss(&'a PssOperatingPoint),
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

const VCO: &str = "* open loop vco\n\
     VC c 0 DC 0 AC 1\nRN c ctl 10k\n\
     BV osc 0 V=sin(2*pi*idtmod(1meg+200k*V(ctl),0,1))\n\
     RL osc 0 1k noisy=0\n.end\n";

/// An open-loop VCO, `sin(2π·idtmod(1 MHz + kv·V(ctl), 0, 1))`, its control
/// behind 10 kΩ. A control `Re(X e^{jω_m t})` moves the phase by
/// `kv·X/(jω_m)` turns and the output by `2π cos(2πθ)` times that, so with
/// the carrier's fundamental `c_1` the output answers by `kv/(2 f_m)·c_1·X`
/// at sideband +1, `−kv/(2 f_m)·conj(c_1)·X` at sideband −1 and nothing
/// elsewhere. The resistor's thermal noise `4kTR` reaches sideband +1 from
/// its own offset and from two harmonics up:
/// `(kv/2)²·4kTR·(1/f_m² + 1/(f_m + 2f_0)²)`. Allowance: 1e-9 of the
/// transfer, 1e-6 of the noise, as for an `idt`.
fn check_vco_small_signal(orbit: Orbit<'_>) {
    let (kv, resistance) = (2.0e5, 1.0e4);
    let carrier = Complex64::new(0.0, -1.0);
    let netlist = parse(VCO);
    let engine = Engine::default();
    let offsets = [0.13 * F0, 0.37 * F0];
    let config = PacConfig::new()
        .with_fundamental(F0)
        .with_sweep(offsets[0], offsets[1], 2)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-MAX_SIDEBAND, MAX_SIDEBAND)
        .with_input_source("vc")
        .with_output_node("osc");
    let (card, request) = (pxf_card(&offsets), noise_request(&offsets));
    let (pac, pxf, noise) = match orbit {
        Orbit::Hb(orbit) => (
            engine.run_pac_from_hb_with_abort(&netlist, config, orbit, &NoAbort),
            engine.run_pxf_card_from_hb_with_abort(&netlist, &card, orbit, &NoAbort),
            engine.run_pnoise_from_hb_request_with_abort(&netlist, &request, orbit, &NoAbort),
        ),
        Orbit::Pss(orbit) => (
            engine.run_pac_from_pss_with_abort(&netlist, config, orbit, &NoAbort),
            engine.run_pxf_card_from_pss_with_abort(&netlist, &card, orbit, &NoAbort),
            engine.run_pnoise_from_pss_request_with_abort(&netlist, &request, orbit, &NoAbort),
        ),
    };
    let (pac, pxf, noise) = (pac.unwrap(), pxf.unwrap(), noise.unwrap());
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

#[test]
fn hb_small_signal_reads_a_behavioral_vcos_phase_modulation_in_closed_form() {
    let hb = Engine::default()
        .run_hb(&parse(VCO), HbConfig::new(F0).with_harmonics(4))
        .unwrap();
    let carrier = spectrum(&hb, "osc")[1];
    assert!(
        (carrier - Complex64::new(0.0, -1.0)).norm() <= 1e-9,
        "the carrier is {carrier}, sin(ωt) is −j"
    );
    check_vco_small_signal(Orbit::Hb(&hb.operating_point));
}

/// Shooting integrates the VCO's constant input exactly, so its orbit is
/// `sin(ωt)` to rounding.
#[test]
fn shooting_reads_a_behavioral_vcos_phase_modulation_in_closed_form() {
    let orbit = pss(&parse(VCO), PssConfig::new(F0).with_points_per_period(256)).unwrap();
    for (time, value) in waveform(&orbit, "osc") {
        let expected = (TAU * F0 * time).sin();
        assert!((value - expected).abs() <= 1e-9, "{value} at {time}");
    }
    check_vco_small_signal(Orbit::Pss(&orbit));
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
        reltol: Some(1e-9),
        abstol: Some(1e-15),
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

const LOOP_FUNDAMENTAL: f64 = 1e5;

/// A loop locked to a quadrature reference, its oscillator `sin` and `cos`
/// of one phase, each in a source of its own.
fn quadrature_loop() -> Netlist {
    parse(
        "* quadrature loop\n\
         VR rs 0 SIN(0 1 100k)\nVQ rc 0 SIN(0 1 100k 0 0 90)\n\
         BS s 0 V=sin(2*pi*idtmod(95k+20k*V(ctl),0,1))\n\
         BC c 0 V=cos(2*pi*idtmod(95k+20k*V(ctl),0,1))\n\
         RS s 0 1k\nRC c 0 1k\n\
         BD pd 0 V=-(V(s)*V(rc)-V(c)*V(rs))\n\
         RL pd f 10k\nCL f 0 2n\nVPROBE f ctl 0\n.end\n",
    )
}

/// The loop's detector gives `−sin(2πφ)`, `φ = θ − f_ref·t`, which 10 kΩ and
/// 2 nF filter into the control. Linearized, the loop is time-invariant and
/// its gain at the probe is `2π·cos(2πφ)·kv·H(jω)/(jω)`, `H` the RC pole,
/// with `cos(2πφ) = error_cosine`.
fn check_loop_gain(orbit: Orbit<'_>, error_cosine: f64, allowance: f64) {
    let config = StbConfig::new()
        .with_sweep(1.0e3, 40.0e3, 5)
        .with_sweep_type(StbSweepType::Decade)
        .with_probe("vprobe");
    let (engine, netlist) = (Engine::default(), quadrature_loop());
    let result = match orbit {
        Orbit::Hb(orbit) => engine.run_stb_from_hb_with_abort(&netlist, config, orbit, &NoAbort),
        Orbit::Pss(orbit) => engine.run_stb_from_pss_with_abort(&netlist, config, orbit, &NoAbort),
    }
    .unwrap();
    for (&offset, &gain) in result.frequencies.iter().zip(&result.loop_gains) {
        let omega = TAU * offset;
        let expected = TAU * error_cosine * 20.0e3
            / (Complex64::new(0.0, omega) * Complex64::new(1.0, omega * 10.0e3 * 2.0e-9));
        assert!(
            (gain - expected).norm() <= allowance * expected.norm(),
            "the loop gain at {offset} Hz is {gain}, the closed form {expected}"
        );
    }
}

/// Locked, nothing ripples and the control sits at `(f_ref − f_0)/kv =
/// 0.25 V`, to the closure of a phase row over `kv·T`: `reltol` of its peak,
/// under two turns, plus the voltage `abstol`.
#[test]
fn two_copies_of_a_phase_lock_a_quadrature_loop() {
    let hb = Engine::default()
        .run_hb(
            &quadrature_loop(),
            HbConfig::new(LOOP_FUNDAMENTAL).with_harmonics(8),
        )
        .unwrap();
    let control = spectrum(&hb, "ctl");
    let (sine, cosine) = (spectrum(&hb, "s")[1], spectrum(&hb, "c")[1]);
    let closure = (1e-6 * 2.0 + 1e-6) / (20.0e3 / LOOP_FUNDAMENTAL);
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
    check_loop_gain(Orbit::Hb(&hb.operating_point), error_phase.re, 1e-9);
}

/// The same loop by shooting, whose phases close to `reltol` of a turn plus
/// `abstol`, so the control to that over `kv·T`. The loop gain follows
/// `cos(2πφ) = √(1 − 0.25²)`, which an error `ε` of the control moves by
/// `0.25·ε/(1 − 0.25²)` of itself.
#[test]
fn shooting_locks_a_quadrature_loop_with_two_copies_of_a_phase() {
    let config = PssConfig::new(LOOP_FUNDAMENTAL)
        .with_points_per_period(256)
        .with_tolerance(1e-9);
    let closure = (1e-9 + config.abstol) / (20.0e3 / LOOP_FUNDAMENTAL);
    let orbit = pss(&quadrature_loop(), config).unwrap();
    for (time, control) in waveform(&orbit, "ctl") {
        assert!(
            (control - 0.25).abs() <= closure,
            "the control is {control} V at {time}, not 0.25 V to {closure:e}"
        );
    }
    for ((time, sine), (_, cosine)) in waveform(&orbit, "s").into_iter().zip(waveform(&orbit, "c"))
    {
        assert!(
            (sine.hypot(cosine) - 1.0).abs() <= 1e-9,
            "the copies part at {time}: {sine}, {cosine}"
        );
    }
    let cosine = (1.0_f64 - 0.25 * 0.25).sqrt();
    let allowance = 0.25 * closure / (1.0 - 0.25 * 0.25) + 1e-9;
    check_loop_gain(Orbit::Pss(&orbit), cosine, allowance);
}

/// A phase nothing answers shows the error of the time grid as turns left
/// over. This control averages half a volt once it repeats, so the phase
/// makes 11 turns in a period, whether or not a settling run counts them.
#[test]
fn shooting_counts_the_turns_of_a_free_phase_past_the_grids_error() {
    let netlist = parse(
        "* a control with corners\n\
         VC c 0 PULSE(0 1 0 1u 1u 4u 10u)\nRN c ctl 10k\nCN ctl 0 1n\n\
         BV osc 0 V=sin(2*pi*idtmod(1meg+200k*V(ctl),0,1))\nRL osc 0 1k\n.end\n",
    );
    for periods in [0, 10] {
        let config = PssConfig::new(1e5)
            .with_points_per_period(256)
            .with_tstab_periods(periods);
        let osc = waveform(&pss(&netlist, config).unwrap(), "osc");
        let turns = osc
            .windows(2)
            .filter(|pair| pair[0].1 < 0.0 && pair[1].1 >= 0.0)
            .count();
        assert_eq!(turns, 11, "after {periods} periods");
        let (first, last) = (osc[0].1, osc[osc.len() - 1].1);
        // The refinement holds the samples to the voltage `reltol`.
        assert!((first - last).abs() <= 1e-3, "{first} and {last}");
    }
}

/// What shooting cannot repeat, or no spectrum can hold, is refused by the
/// name of the source, with the count or the growth that decides it.
#[test]
fn shooting_refuses_a_behavioral_phase_that_has_no_periodic_orbit() {
    let refusal = |deck: &str, config: PssConfig| {
        pss(&parse(deck), config.with_points_per_period(256))
            .map(drop)
            .expect_err(deck)
    };
    let source = |value: &str| format!("* refused\nBV osc 0 V={value}\nRL osc 0 1k\n.end\n");
    let fraction = refusal(
        &source("sin(2*pi*idtmod(1.04meg,0,1))"),
        PssConfig::new(1e5),
    );
    assert!(
        fraction.contains("idtmod in 'BV' turns 10.4 times in one period of the 100 kHz"),
        "{fraction}"
    );
    let growing = refusal(
        "* refused\nVC ctl 0 DC 0.1\nBV osc 0 V=sin(2*pi*sdt(1meg+100k*V(ctl)))\n\
         RL osc 0 1k\n.end\n",
        PssConfig::new(F0),
    );
    assert!(
        growing.contains("'BV'") && growing.contains("idtmod()"),
        "{growing}"
    );
    let unsettled = refusal(
        "* a control on its way up\n\
         VC c 0 PULSE(0 1 0 1u 1u 4u 10u)\nRN c ctl 10k\nCN ctl 0 10n\n\
         BV osc 0 V=sin(2*pi*idtmod(1meg+2meg*V(ctl),0,1))\nRL osc 0 1k\n.end\n",
        PssConfig::new(1e5).with_tstab_periods(2),
    );
    assert!(
        unsettled.contains("idtmod in 'BV' turned")
            && unsettled.contains("Raise the stabilization time (tstab)"),
        "{unsettled}"
    );
    let autonomous = refusal(
        &source("sin(2*pi*idtmod(1meg,0,1))"),
        PssConfig::autonomous()
            .with_period_guess(1.0 / F0)
            .with_oscillator_node("osc"),
    );
    assert!(
        autonomous.contains("autonomous PSS cannot carry idtmod() in behavioral source 'BV'"),
        "{autonomous}"
    );
    // Shooting itself has no trouble with a sawtooth; its spectrum does.
    let sawtooth = parse(
        "* a phase on a node\nVC c 0 DC 0 AC 1\nRN c ctl 1k\n\
         BP ph 0 V=idtmod(1meg+100k*V(ctl),0.25,1)\nRP ph 0 1k\n.end\n",
    );
    let orbit = pss(&sawtooth, PssConfig::new(F0).with_points_per_period(256)).unwrap();
    let error = Engine::default()
        .run_pac_from_pss_with_abort(
            &sawtooth,
            PacConfig::new()
                .with_fundamental(F0)
                .with_sweep(1e5, 1e5, 1)
                .with_sidebands(-1, 1)
                .with_input_source("vc")
                .with_output_node("ph"),
            &orbit,
            &NoAbort,
        )
        .map(drop)
        .expect_err("a sawtooth has no spectrum")
        .to_string();
    assert!(
        error.contains("'BP' jumps where the phase of its idtmod() wraps"),
        "{error}"
    );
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

/// Quasi-periodic analysis and the envelope's continuation have no place for
/// a phase's whole turns.
#[test]
fn quasi_periodic_and_envelope_analysis_refuse_a_behavioral_phase() {
    let (engine, netlist) = (Engine::default(), parse(VCO));
    let quasi_periodic = engine
        .run_qpss(&netlist, QpssConfig::new(vec![F0, 1.414 * F0], vec![1, 1]))
        .map(drop)
        .expect_err("two free-running tones")
        .to_string();
    assert!(
        quasi_periodic
            .contains("quasi-periodic analysis cannot carry idtmod() in behavioral source 'BV'"),
        "{quasi_periodic}"
    );
    let envelope = engine
        .run_envelope_with_abort(
            &netlist,
            HbConfig::new(F0).with_harmonics(3),
            &["VC".into()],
            2.0 / F0,
            0.1 / F0,
            &NoAbort,
        )
        .map(drop)
        .expect_err("a continued carrier")
        .to_string();
    assert!(
        envelope.contains("does not carry the phase of idtmod() in behavioral source 'BV'"),
        "{envelope}"
    );
}
