//! Code models the circuit builder translates onto native devices.
//!
//! A translated A-card runs the analyses the native devices run, the
//! periodic ones among them, which the code-model host refuses. Its answers
//! in the analyses both run are pinned by the ngspice oracle tables and the
//! deck tests in `xspice_analog_models`; these tests pin what translation
//! adds and what it must keep.

use rspice_core::Complex64;
use rspice_core::analysis::{HbConfig, PacConfig, PacSweepType, PssConfig};
use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}\n{deck}"))
}

fn node(names: &[String], name: &str) -> usize {
    names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} in {names:?}"))
}

/// Linear code models become controlled sources and resistors, so a periodic
/// steady state runs through them and each output follows its law at every
/// instant: the gain with its offsets, the weighted sum, and the
/// potentiometer's divider.
#[test]
fn translated_linear_code_models_run_a_periodic_steady_state() {
    let deck = "\
* periodic linear code models
vin in 0 sin(0.5 1 1k)
vb b 0 0.25
again in g gain1
.model gain1 gain(gain=2 in_offset=0.1 out_offset=-0.3)
rg g 0 1k
asum [in b] s sum1
.model sum1 summer(in_gain=[3 -1] in_offset=[0 0.5] out_gain=0.5 out_offset=0.2)
rs s 0 1k
apot 0 w in pot1
.model pot1 potentiometer(r=10k position=0.25)
rw w 0 1meg
.end
";
    let result = Engine::default()
        .run_pss(&parse(deck), PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs through the translations: {error}"))
        .result;
    let wave = |name: &str| {
        &result
            .waveform(1 + node(&result.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"))
            .values
    };
    let (input, gain, sum, wiper) = (wave("in"), wave("g"), wave("s"), wave("w"));
    // The wiper divides V(in) between 2.5k (ground at r0 to the wiper) and
    // 7.5k (the wiper to V(in) at r1), with the 1 Meg load across the 2.5k.
    let lower = 2.5e3 * 1e6 / (2.5e3 + 1e6);
    for index in 0..input.len() {
        let v = input[index];
        // Each output is solved to the shooting's tolerance on its own scale.
        let close = |label: &str, got: f64, want: f64| {
            assert!(
                (got - want).abs() <= 1e-6 * want.abs().max(1.0),
                "{label} at sample {index}: {got} against {want}"
            );
        };
        close("gain", gain[index], 2.0 * (v + 0.1) - 0.3);
        close("summer", sum[index], 0.5 * (3.0 * v - (0.25 + 0.5)) + 0.2);
        close("potentiometer", wiper[index], v * lower / (7.5e3 + lower));
    }
}

/// A translated `s_xfer` is its rational transfer in harmonic balance too:
/// the fundamental of a second-order Butterworth low-pass at 1 kHz equals the
/// same deck's AC answer, both from the same native elements.
#[test]
fn translated_s_xfer_answers_harmonic_balance_with_its_transfer() {
    // The prototype's damping as the deck writes it.
    let damping = "1.414214";
    let deck = format!(
        "\
* s_xfer in harmonic balance
vin in 0 sin(0 1 1k) ac 1
afilt in out filter1
.model filter1 s_xfer(gain=1 num_coeff=[1] den_coeff=[1 {damping} 1] int_ic=[0 0]
+ denormalized_freq=6283.185307)
rout out 0 1meg
.end
"
    );
    let netlist = parse(&deck);
    let engine = Engine::default();
    let ac = engine
        .run_ac(&netlist, &[1e3])
        .expect("AC solves")
        .pop()
        .expect("one point");
    let expected = ac.voltages[node(&ac.node_names, "out")];
    // At the denormalized corner the prototype gives 1/(j·1.414214).
    let analytic = Complex64::new(1.0, 0.0) / Complex64::new(0.0, damping.parse::<f64>().unwrap());
    assert!(
        (expected - analytic).norm() <= 1e-9,
        "AC {expected} against {analytic}"
    );
    let config = HbConfig::new(1e3);
    let hb = engine
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance runs: {error}"));
    assert!(hb.converged);
    let out = hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("out"))
        .expect("V(out) solved");
    // SIN(0 1 1k) is sin(ωt): its phasor is -j against the AC drive's 1.
    let fundamental = out.coefficients[1];
    let want = expected * Complex64::new(0.0, -1.0);
    assert!(
        (fundamental - want).norm() <= config.tolerance * 1.0 + config.abstol,
        "HB fundamental {fundamental} against {want}"
    );
}

/// The translation reads its parameters from the code model's own
/// declarations and `init`, so a parameter the code model refuses is refused
/// in the same words.
#[test]
fn a_parameter_the_code_model_refuses_is_refused_unchanged() {
    let deck = "\
* improper s_xfer denormalization
vin in 0 dc 1
afilt in out filter1
.model filter1 s_xfer(num_coeff=[1] den_coeff=[1 1] denormalized_freq=0)
rout out 0 1k
.op
.end
";
    let error = Engine::default()
        .run_dc_op(&parse(deck))
        .expect_err("a zero denormalization frequency is refused")
        .to_string();
    assert!(
        error.contains("Failed to initialize XSPICE instance 'AFILT'")
            && error.contains("denormalized_freq must be finite and non-zero"),
        "{error}"
    );
}

fn s_xfer_deck(title: &str, output: &str, gain: f64, numerator: &str, denominator: &str) -> String {
    format!(
        "* {title}\nV1 in 0 dc 0 ac 1\nA1 in {output} filt\n.model filt s_xfer(gain={gain:e} \
         num_coeff=[{numerator}] den_coeff=[{denominator}])\nRload out 0 1\n.end\n"
    )
}

fn ac_out(engine: &Engine, netlist: &Netlist, frequency: f64) -> Complex64 {
    let point = engine
        .run_ac(netlist, &[frequency])
        .unwrap_or_else(|error| panic!("AC at {frequency:e} Hz solves: {error}"))
        .remove(0);
    point.voltages[node(&point.node_names, "out")]
}

fn close(actual: f64, expected: f64) {
    // A complex norm would itself underflow for some of these finite gains.
    assert!(
        actual.is_finite() && (actual - expected).abs() <= 5e-14 * expected.abs(),
        "{actual:e} != {expected:e}"
    );
}

/// A power of s common to numerator and denominator is cancelled before the
/// transfer is realized: its modes feed nothing and nothing reads them, so
/// the answer is the reduced transfer's, at DC too, and its poles are the
/// reduced transfer's. A transfer that is identically zero drives zero, even
/// on what would be its pole.
#[test]
fn s_xfer_cancels_common_powers_of_s_and_drives_a_zero_transfer_as_zero() {
    let engine = Engine::default();
    let unit = Complex64::new(1.0, 0.0);
    for (gain, numerator, denominator, frequency, expected, poles) in [
        (1.0, "1 0", "1 0", 0.0, unit, vec![]),
        // 2·3s²/(s³ + 2s²) = 6/(s + 2).
        (
            2.0,
            "3 0 0",
            "1 2 0 0",
            0.0,
            Complex64::new(3.0, 0.0),
            vec![-2.0],
        ),
        (
            2.0,
            "3 0 0",
            "1 2 0 0",
            1.0 / std::f64::consts::TAU,
            Complex64::new(6.0, 0.0) / Complex64::new(2.0, 1.0),
            vec![-2.0],
        ),
        (0.0, "1", "1 0", 0.0, Complex64::new(0.0, 0.0), vec![]),
        (
            1.0,
            "0",
            "1 0 1",
            1.0 / std::f64::consts::TAU,
            Complex64::new(0.0, 0.0),
            vec![],
        ),
    ] {
        let deck = s_xfer_deck("cancelled powers", "out", gain, numerator, denominator);
        let netlist = parse(&deck);
        let actual = ac_out(&engine, &netlist, frequency);
        if expected.re == 0.0 && expected.im == 0.0 {
            assert_eq!(actual, expected, "{deck}");
        } else {
            close(actual.re, expected.re);
            close(
                actual.im.abs() + expected.re.abs(),
                expected.im.abs() + expected.re.abs(),
            );
            assert_eq!(actual.im.signum(), expected.im.signum(), "{deck}");
        }
        let spectrum = engine.run_pole_spectrum(&netlist).unwrap();
        assert!(spectrum.evidence.is_qualified(), "{deck}");
        assert_eq!(
            spectrum.poles.len(),
            poles.len(),
            "{deck}: {:?}",
            spectrum.poles
        );
        for (pole, expected) in spectrum.poles.iter().zip(&poles) {
            assert!(
                (pole - Complex64::new(*expected, 0.0)).norm() < 1e-10,
                "{deck}: {pole}"
            );
        }
    }
}

/// The realization is balanced: its states are scaled by powers of two so
/// that each stamped value sits near one, so a transfer whose coefficients
/// span the double range keeps its answer to rounding, at either sign.
#[test]
fn s_xfer_with_coefficients_across_the_double_range_keeps_its_transfer() {
    let large_frequency = 1e200;
    let inverse_omega = 1.0 / (std::f64::consts::TAU * large_frequency);
    let corner_ratio = std::f64::consts::TAU * 0.1;
    let lowpass = Complex64::new(1.0, -corner_ratio) / (1.0 + corner_ratio * corner_ratio);
    let highpass = Complex64::new(corner_ratio * corner_ratio, corner_ratio)
        / (1.0 + corner_ratio * corner_ratio);
    let list = |values: &[f64]| {
        values
            .iter()
            .map(|value| format!("{value:e}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let engine = Engine::default();
    for (gain, numerator, denominator, frequency, expected) in [
        (
            1.0,
            vec![1.0],
            vec![1.0, 1.0],
            large_frequency,
            Complex64::new(0.0, -inverse_omega),
        ),
        (
            1.0,
            vec![1e-300],
            vec![1.0, 1e-300],
            0.0,
            Complex64::new(1.0, 0.0),
        ),
        (1.0, vec![1e-300], vec![1.0, 1e-300], 1e-301, lowpass),
        (
            1e-308,
            vec![1e308, 0.0],
            vec![1.0, 1.0],
            large_frequency,
            Complex64::new(1.0, inverse_omega),
        ),
        (
            1e308,
            vec![1e-308, 0.0],
            vec![1.0, 1e-300],
            1e-301,
            highpass,
        ),
        (
            1e-300,
            vec![1e-300],
            vec![1.0, 1e-300],
            0.0,
            Complex64::new(1e-300, 0.0),
        ),
        (
            1e300,
            vec![1e300],
            vec![1.0, 1e300],
            0.0,
            Complex64::new(1e300, 0.0),
        ),
        (
            1.0,
            vec![f64::from_bits(2)],
            vec![1.0, f64::from_bits(1)],
            0.0,
            Complex64::new(2.0, 0.0),
        ),
        (
            1.0,
            vec![f64::MAX],
            vec![1.0, f64::MAX],
            0.0,
            Complex64::new(1.0, 0.0),
        ),
        (
            f64::MAX,
            vec![1e300],
            vec![1.0, 1e300],
            0.0,
            Complex64::new(f64::MAX, 0.0),
        ),
    ] {
        for sign in [-1.0, 1.0] {
            let deck = s_xfer_deck(
                "balanced",
                "out",
                sign * gain,
                &list(&numerator),
                &list(&denominator),
            );
            let actual = ac_out(&engine, &parse(&deck), frequency);
            close(actual.re, sign * expected.re);
            close(actual.im, sign * expected.im);
        }
    }
}

/// Every refusal names the instance and says why: a frequency on a pole of
/// the transfer, a state below the smallest double there, and a transfer
/// whose own coefficient is beyond the double range, which no balancing of
/// its states can bring back. A refusal never names a private node.
#[test]
fn s_xfer_refusals_name_the_instance_and_the_reason() {
    let engine = Engine::default();
    let refused = |error: rspice_core::SimulationError, context: &str| {
        let message = error.to_string();
        assert!(message.contains("A1"), "{context}: {message}");
        assert!(!message.contains("__"), "{context}: {message}");
        message
    };
    for (numerator, denominator, frequency, poles, imaginary) in [
        ("1", "1 0", 0.0, 1, 0.0),
        ("1", "1 0 1", 1.0 / std::f64::consts::TAU, 2, 1.0),
    ] {
        let netlist = parse(&s_xfer_deck("pole", "out", 1.0, numerator, denominator));
        let message = refused(
            engine.run_ac(&netlist, &[frequency]).unwrap_err(),
            "AC on a pole",
        );
        assert!(message.contains("pole"), "{message}");
        // Noise reads only positive frequencies.
        if frequency > 0.0 {
            refused(
                engine
                    .run_noise_named_with_input_source_and_abort(
                        &netlist,
                        "out",
                        None,
                        "V1",
                        &[frequency],
                        300.15,
                        &rspice_core::NoAbort,
                    )
                    .unwrap_err(),
                "noise on a pole",
            );
        }
        let spectrum = engine.run_pole_spectrum(&netlist).unwrap();
        assert!(spectrum.evidence.is_qualified());
        assert_eq!(spectrum.poles.len(), poles);
        for pole in &spectrum.poles {
            assert!(pole.re.abs() < 1e-12 && (pole.im.abs() - imaginary).abs() < 1e-12);
        }
    }
    // s²/(s² + 1) at 1e200 Hz: its lowest state is 1/ω² there.
    let netlist = parse(&s_xfer_deck("underflow", "out", 1.0, "1 0 0", "1 0 1"));
    refused(
        engine.run_ac(&netlist, &[1e200]).unwrap_err(),
        "a state below the double range",
    );
    for output in ["out", "%id[out 0]"] {
        for (gain, numerator) in [(100.0, "1e308"), (10.0, "1e308 0"), (-10.0, "1e308 0")] {
            let deck = s_xfer_deck("beyond range", output, gain, numerator, "1 1");
            refused(engine.run_dc_op(&parse(&deck)).unwrap_err(), &deck);
        }
    }
}

/// A sine-driven `s_xfer`, from `in` to `out`, whose loop `feedback` closes
/// or leaves open.
fn periodic_s_xfer_deck(gain: f64, denominator: &str, fundamental: f64, feedback: bool) -> String {
    let around = if feedback {
        "Rs s in 1k\nRf out in 1k\n"
    } else {
        "Rs s in 1\nRload out 0 1\n"
    };
    format!(
        "* periodic s_xfer\nV1 s 0 sin(0 1 {fundamental}) ac 1\n{around}A1 in out filt\n.model filt \
         s_xfer(gain={gain:e} num_coeff=[1] den_coeff=[{denominator}])\n.end\n"
    )
}

/// Harmonic balance and periodic AC solve the native network. A harmonic or
/// sideband on a translated transfer's pole leaves that network singular
/// when nothing closes a loop around the transfer, and they then name the
/// instance as AC does. Inside a feedback loop the same transfer solves.
#[test]
fn harmonic_balance_and_periodic_ac_name_a_translated_pole_they_land_on() {
    let engine = Engine::default();
    let named = |error: rspice_core::SimulationError, context: &str| {
        let message = error.to_string();
        assert!(
            message.contains("A1") && message.contains("pole") && !message.contains("__"),
            "{context}: {message}"
        );
    };
    // An integrator's pole is at DC, which every steady state holds; s² + 1
    // has its poles on a fundamental of 1/(2π) Hz.
    let resonance = 1.0 / std::f64::consts::TAU;
    for (denominator, fundamental) in [("1 0", 1e3), ("1 0 1", resonance)] {
        let netlist = parse(&periodic_s_xfer_deck(1.0, denominator, fundamental, false));
        named(
            engine
                .run_hb(&netlist, HbConfig::new(fundamental))
                .unwrap_err(),
            denominator,
        );
    }
    let netlist = parse(&periodic_s_xfer_deck(1.0, "1 0 1", 1e3, false));
    let pac = PacConfig::new()
        .with_fundamental(1e3)
        .with_sweep(resonance, resonance, 1)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-1, 1)
        .with_input_source("V1")
        .with_output_node("out");
    named(engine.run_pac(&netlist, pac).unwrap_err(), "PAC");

    // −k/s with k = 2π·1 kHz between equal resistors: the loop holds V(in)
    // at zero at DC, and V(out)/V(s) = −k/(2s + k), −1/(1 + 2j) at 1 kHz.
    let k = std::f64::consts::TAU * 1e3;
    let netlist = parse(&periodic_s_xfer_deck(-k, "1 0", 1e3, true));
    let ac = ac_out(&engine, &netlist, 1e3);
    let analytic = -Complex64::new(1.0, 0.0) / Complex64::new(1.0, 2.0);
    assert!((ac - analytic).norm() <= 1e-9, "AC {ac} against {analytic}");
    let config = HbConfig::new(1e3);
    let hb = engine
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance solves the loop: {error}"));
    assert!(hb.converged);
    let out = hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("out"))
        .expect("V(out) solved");
    // SIN(0 1 1k) is sin(ωt): its phasor is −j against the AC drive's 1.
    let want = ac * Complex64::new(0.0, -1.0);
    assert!(
        (out.coefficients[1] - want).norm() <= config.tolerance + config.abstol,
        "HB fundamental {} against {want}",
        out.coefficients[1]
    );
}
