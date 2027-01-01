//! Harmonic balance carries an `idtmod` as an integral that turns a whole
//! number of times a period: its phase `θ(t) = k·M·t/T + y(t)` with `y`
//! periodic, `k` the turns its input's mean makes, and the site handed `θ`
//! to wrap. Each case is held to a closed form: frequency modulation's
//! Bessel sidebands, a phase loop whose small-signal response is exact, and
//! the refusals of a count that is not whole and of a wrap the circuit
//! sees.

use super::{
    Complex64, Engine, F0, HbConfig, Netlist, SimulationConfig, node, operator_deck, run_hb,
    write_model,
};
use rspice_core::NoAbort;
use std::f64::consts::TAU;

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

/// The harmonics of `sin(m·ωt − β·cos(ωt) + c)`, `e^{jc}` = `phase`, as
/// harmonic balance reports them (`c_0` the mean, `c_k` the peak phasor):
/// by Jacobi–Anger `e^{−jβ cos ωt} = Σ (−j)^n J_n(β) e^{jnωt}`, so each `n`
/// puts `w_n = −j (−j)^n J_n(β) e^{jc}` at harmonic `m + n`, its real part
/// on the mean and its conjugate on the harmonic a negative one folds to.
fn fm_spectrum(carrier: i32, beta: f64, phase: Complex64, harmonics: usize) -> Vec<Complex64> {
    let mut spectrum = vec![Complex64::new(0.0, 0.0); harmonics + 1];
    for n in -40..=40 {
        let w =
            Complex64::new(0.0, -1.0) * Complex64::new(0.0, -1.0).powi(n) * bessel(n, beta) * phase;
        let harmonic = carrier + n;
        match harmonic {
            0 => spectrum[0] += w.re,
            h if h.unsigned_abs() as usize <= harmonics => {
                if h > 0 {
                    spectrum[h as usize] += w;
                } else {
                    spectrum[h.unsigned_abs() as usize] += w.conj();
                }
            }
            _ => {}
        }
    }
    spectrum
}

/// A VCO, `sin(2π·idtmod(3 MHz + 200 kHz/V·V(in), 0, 1))`, driven by
/// `sin(ωt)` at 1 MHz: its phase turns three times a period and swings by
/// `200 kHz/V / 1 MHz = 0.2` radian, so `V(out) = sin(3ωt − 0.2 cos(ωt) + c)`
/// with Bessel sidebands, the phase `c` free: nothing in the circuit fixes
/// where the VCO's turns start. `c` is read from the third harmonic and every
/// harmonic held to the closed form, to 1e-9 of the largest; sixteen
/// harmonics leave out sidebands of order `J_13(0.2) ≈ 1e-23`.
#[test]
fn an_idtmod_vco_turns_whole_times_a_period_with_its_bessel_sidebands() {
    const HARMONICS: usize = 16;
    let (model, deck) = operator_deck(
        "idtmod_fm",
        "SIN(0 1 1meg)",
        "sin(6.283185307179586 * idtmod(3.0e6 + 2.0e5 * V(in), 0.0, 1.0))",
    );
    let result = run_hb(&deck, HARMONICS);
    let _ = std::fs::remove_file(model);
    let actual = node(&result, "out");
    let mut phase = Complex64::new(1.0, 0.0);
    for _ in 0..20 {
        let predicted = fm_spectrum(3, 0.2, phase, HARMONICS)[3];
        phase *= actual[3] / predicted;
        phase /= phase.norm();
    }
    let expected = fm_spectrum(3, 0.2, phase, HARMONICS);
    let scale = expected
        .iter()
        .map(|value| value.norm())
        .fold(0.0, f64::max);
    for (k, (value, want)) in actual.iter().zip(&expected).enumerate() {
        assert!(
            (value - want).norm() <= 1.0e-9 * scale,
            "harmonic {k} is {value}, the closed form {want}"
        );
    }
}

/// A VCO whose input averages 3.4 MHz turns 3.4 times in a 1 MHz period:
/// its phase cannot repeat, and harmonic balance says so by the count.
#[test]
fn an_idtmod_that_turns_a_fraction_of_a_time_a_period_is_refused_by_its_count() {
    let (model, deck) = operator_deck(
        "idtmod_fraction",
        "SIN(0 1 1meg)",
        "sin(6.283185307179586 * idtmod(3.4e6, 0.0, 1.0))",
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let error = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, HbConfig::new(F0).with_harmonics(8))
        .map(drop)
        .expect_err("a fractional turn count has no periodic orbit");
    let _ = std::fs::remove_file(model);
    assert!(
        error.to_string().contains(
            "idtmod in 'XVA' turns 3.4 times in one period of the 1 MHz fundamental, so its \
             phase cannot repeat at that fundamental. Choose a fundamental whose period holds \
             a whole number of its turns."
        ),
        "{error}"
    );
}

/// A wrapped phase fed straight to the circuit is a sawtooth: the module's
/// equations jump at each wrap, which no spectrum holds, and harmonic
/// balance refuses it once it has the orbit, by operator and module. The
/// same phase through `sin(2π·phase)`, continuous across the wrap, is the
/// VCO above.
#[test]
fn an_idtmod_whose_wrap_the_circuit_sees_is_refused() {
    let (model, deck) = operator_deck(
        "idtmod_sawtooth",
        "SIN(0 1 1meg)",
        "idtmod(3.0e6, 0.0, 1.0)",
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let error = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, HbConfig::new(F0).with_harmonics(8))
        .map(drop)
        .expect_err("a sawtooth jumps at every wrap");
    let _ = std::fs::remove_file(model);
    let text = error.to_string();
    assert!(
        text.contains("Verilog-A device 'XVA'")
            && text.contains("the module's equations jump where its phase wraps")
            && text.contains("such as sin(2*pi*phase)"),
        "{text}"
    );
}

/// An open-loop VCO, `V(out) = sin(2π·idtmod(1 MHz + kv·V(ctl), 0, 1))`, its
/// control behind 10 kΩ. A control `Re(X e^{jω_m t})` moves the phase by
/// `kv·X/(jω_m)` turns and the output by `2π cos(2πθ)` times that, so with
/// the carrier's fundamental `c_1` periodic AC and PXF see `kv/(2 f_m)·c_1·X`
/// at sideband +1, `−kv/(2 f_m)·conj(c_1)·X` at sideband −1 and nothing
/// elsewhere, exactly. The resistor's thermal noise `4kTR` reaches sideband
/// +1 from its own offset and from two harmonics up:
/// `(kv/2)²·4kTR·(1/f_m² + 1/(f_m + 2f_0)²)`. Allowance: 1e-9 of the
/// transfer, 1e-6 of the noise, as for an `idt`.
#[test]
fn periodic_small_signal_reads_an_idtmod_vcos_phase_modulation_in_closed_form() {
    use rspice_core::analysis::pac::{PacConfig, PacSweepType};
    use rspice_core::constants::K_BOLTZMANN;
    use rspice_core::engine::{PeriodicNoiseRequest, PeriodicNoiseSidebands};
    use rspice_core::netlist::{FreqVariation, PeriodicSourceSelector, PeriodicSweep, PxfCard};
    const MAX_SIDEBAND: i32 = 4;
    let (kv, resistance) = (2.0e5, 1.0e4);
    let model = write_model(
        "idtmod_pac_vco",
        "`include \"disciplines.vams\"\n\
         module idtmod_pac_vco(ctl, out);\n\
         inout ctl, out;\n\
         electrical ctl, out;\n\
         analog V(out) <+ sin(6.283185307179586 * idtmod(1.0e6 + 2.0e5 * V(ctl), 0.0, 1.0));\n\
         endmodule\n",
    );
    let deck = format!(
        "* idtmod vco periodic small signal\nVC c 0 DC 0\nRN c ctl 10k\nXV ctl out idtmod_pac_vco\n\
         .va \"{model}\" idtmod_pac_vco\n.end\n"
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let hb = engine
        .run_hb(
            &netlist,
            HbConfig::new(F0).with_harmonics(2 * MAX_SIDEBAND as usize),
        )
        .unwrap_or_else(|error| panic!("HB must run: {error}\n{deck}"));
    let carrier = node(&hb, "out")[1];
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
                .with_output_node("out"),
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("PAC must run: {error}\n{deck}"));
    let pxf = engine
        .run_pxf_card_from_hb_with_abort(
            &netlist,
            &PxfCard {
                sweep: PeriodicSweep {
                    variation: FreqVariation::Lin,
                    points: 2,
                    start_freq: offsets[0],
                    stop_freq: offsets[1],
                },
                input_source: "vc".into(),
                input_sideband: 0,
                output_node: "out".into(),
                output_ref: None,
                output_sideband: 1,
                max_sideband: MAX_SIDEBAND,
                reltol: Some(1e-9),
                abstol: Some(1e-15),
                source: PeriodicSourceSelector::Preceding,
            },
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("PXF must run: {error}\n{deck}"));
    let noise = engine
        .run_pnoise_from_hb_request_with_abort(
            &netlist,
            &PeriodicNoiseRequest {
                sampling: None,
                offsets: &offsets,
                output_node: "out",
                output_ref: None,
                input_source: None,
                max_sideband: MAX_SIDEBAND,
                sidebands: PeriodicNoiseSidebands {
                    input: 0,
                    output: 1,
                },
            },
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("pnoise must run: {error}\n{deck}"));
    let _ = std::fs::remove_file(&model);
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
        let thermal = 4.0 * K_BOLTZMANN * 300.15 * resistance;
        let expected = (0.5 * kv).powi(2)
            * thermal
            * carrier.norm_sqr()
            * (offset.powi(-2) + (offset + 2.0 * F0).powi(-2));
        assert!(
            (noise.output_noise[index] - expected).abs() <= 1e-6 * expected,
            "pnoise at {offset} Hz: {} against {expected}",
            noise.output_noise[index]
        );
    }
}

/// A phase-locked loop whose detector reads the phase error alone: a VCO
/// with quadrature outputs, `sin` and `cos` of `2π·idtmod(95 kHz + 20 kHz/V·
/// V(ctl), 0, 1)`, against a 100 kHz quadrature reference gives
/// `V(pd) = −sin(2π·φ)`, `φ = θ − f_ref·t`, filtered by 10 kΩ and 2 nF into
/// the control through the probe. Locked, `φ` is constant, nothing ripples,
/// and the control sits at `(f_ref − f_0)/kv = 0.25 V`, to the phase row's
/// closure over `kv·T`: `reltol` of its peak, under two turns, plus the
/// voltage `abstol`. The detector then reads `0.25 V` to the node
/// tolerance. Linearized, the loop is time-invariant: around the probe the
/// loop gain is `2π·cos(2πφ)·kv·H(jω)/(jω)`, `H` the RC pole, which periodic
/// STB reads to 1e-9.
#[test]
fn a_quadrature_phase_locked_loop_locks_and_reads_its_closed_form_loop_gain() {
    use rspice_core::analysis::stb::{StbConfig, StbSweepType};
    let model = write_model(
        "idtmod_quadrature_vco",
        "`include \"disciplines.vams\"\n\
         module idtmod_quadrature_vco(ctl, s, c);\n\
         inout ctl, s, c;\n\
         electrical ctl, s, c;\n\
         parameter real f0 = 95.0e3;\n\
         parameter real kv = 20.0e3;\n\
         real phase;\n\
         analog begin\n\
         phase = idtmod(f0 + kv * V(ctl), 0.0, 1.0);\n\
         V(s) <+ sin(6.283185307179586 * phase);\n\
         V(c) <+ cos(6.283185307179586 * phase);\n\
         end\n\
         endmodule\n",
    );
    let deck = format!(
        "* quadrature pll\n\
         VR rs 0 SIN(0 1 100k)\n\
         VQ rc 0 SIN(0 1 100k 0 0 90)\n\
         XV ctl s c idtmod_quadrature_vco\n\
         B1 pd 0 V=-(V(s)*V(rc)-V(c)*V(rs))\n\
         RL pd f 10k\n\
         CL f 0 2n\n\
         VPROBE f ctl 0\n\
         .va \"{model}\" idtmod_quadrature_vco\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let fundamental = 100.0e3;
    let hb = engine
        .run_hb(&netlist, HbConfig::new(fundamental).with_harmonics(8))
        .unwrap_or_else(|error| panic!("HB must run: {error}\n{deck}"));
    let spectrum = |name: &str| node(&hb, name);
    let (control, detector, sine) = (spectrum("ctl"), spectrum("pd"), spectrum("s"));
    // `sin(ωt + 2πφ)` has `c_1 = −j e^{j2πφ}`.
    let error_phase = Complex64::new(0.0, 1.0) * sine[1] / sine[1].norm();
    let (reltol, vntol) = (1e-6, 1e-6);
    let closure = (reltol * 2.0 + vntol) / (20.0e3 / fundamental);
    assert!(
        (control[0].re - 0.25).abs() <= closure,
        "the control is {} V, not 0.25 V to {closure:e}",
        control[0].re
    );
    assert!(
        (detector[0].re + error_phase.im).abs() <= reltol * 0.25 + vntol,
        "the detector reads {} V, the phase error's −sin(2πφ) is {}",
        detector[0].re,
        -error_phase.im
    );
    for (k, ripple) in control.iter().enumerate().skip(1) {
        assert!(
            ripple.norm() <= closure,
            "the control ripples at harmonic {k}: {ripple}"
        );
    }
    let pole = 1.0 / (10.0e3 * 2.0e-9);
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
        .unwrap_or_else(|error| panic!("periodic STB must run: {error}\n{deck}"));
    let _ = std::fs::remove_file(&model);
    for (&offset, &gain) in result.frequencies.iter().zip(&result.loop_gains) {
        let omega = TAU * offset;
        let expected = TAU * error_phase.re * 20.0e3
            / (Complex64::new(0.0, omega) * Complex64::new(1.0, omega / pole));
        assert!(
            (gain - expected).norm() <= 1e-9 * expected.norm(),
            "the loop gain at {offset} Hz is {gain}, the closed form {expected}"
        );
    }
}
