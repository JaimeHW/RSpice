//! LAPLACE controlled sources validated against closed forms in every
//! analysis domain: DC operating point, AC magnitude, and transient step
//! response. The parse-time state-space realization must behave exactly
//! like the transfer function it encodes.

use super::op_point;

use op_point::op_voltage;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

const FC: f64 = 1000.0; // 1 kHz corner for the first-order tests
const WC: f64 = 2.0 * std::f64::consts::PI * FC;

fn ac_magnitude(deck: &str, node: &str, freq: f64) -> f64 {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let results = engine.run_ac(&netlist, &[freq]).expect("ac solves");
    let result = &results[0];
    let idx = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from AC result"));
    result.voltages[idx].norm()
}

fn lowpass_deck() -> String {
    format!(
        "\
* first-order laplace lowpass
vin in 0 dc 1 ac 1
e1 out 0 laplace {{v(in)}} = {{1/(1+s/{WC})}}
rl out 0 1k
.end
"
    )
}

#[test]
fn lowpass_dc_gain_is_unity() {
    let v = op_voltage(&lowpass_deck(), "out");
    assert!((v - 1.0).abs() < 1e-6, "H(0) = 1: got {v}");
}

#[test]
fn lowpass_ac_matches_the_closed_form() {
    // |H(j2πf)| = 1/sqrt(1 + (f/fc)^2)
    for (freq, _label) in [
        (FC, "corner"),
        (10.0 * FC, "decade above"),
        (FC / 10.0, "decade below"),
    ] {
        let expected = 1.0 / (1.0 + (freq / FC).powi(2)).sqrt();
        let got = ac_magnitude(&lowpass_deck(), "out", freq);
        assert!(
            (got - expected).abs() / expected < 0.01,
            "|H| at {freq} Hz: got {got}, want {expected}"
        );
    }
}

#[test]
fn lowpass_step_response_matches_the_time_constant() {
    // Drive with a fast-edge pulse; v(out) = 1 - exp(-t/tau), tau = 1/wc.
    let tau = 1.0 / WC;
    let deck = format!(
        "\
* laplace lowpass step
vin in 0 pulse(0 1 0 1n 1n 1 2)
e1 out 0 laplace {{v(in)}} = {{1/(1+s/{WC})}}
rl out 0 1k
.tran {step} {stop}
.end
",
        step = tau / 200.0,
        stop = 3.0 * tau,
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_tran(&netlist, 3.0 * tau, tau / 200.0)
        .expect("transient runs");
    let out_idx = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out present");

    for target in [0.5 * tau, 1.0 * tau, 2.0 * tau] {
        let (k, _) = result
            .time
            .iter()
            .enumerate()
            .min_by(|a, b| {
                (a.1 - target)
                    .abs()
                    .partial_cmp(&(b.1 - target).abs())
                    .unwrap()
            })
            .unwrap();
        let t = result.time[k];
        let got = result.voltages[out_idx][k];
        let expected = 1.0 - (-t / tau).exp();
        assert!(
            (got - expected).abs() < 0.01,
            "step response at t={t}: got {got}, want {expected}"
        );
    }
}

#[test]
fn second_order_resonance_peaks_at_one_over_two_zeta() {
    // H = wn^2 / (s^2 + 2*zeta*wn*s + wn^2), zeta = 0.2:
    // |H(j*wn)| = 1/(2*zeta) = 2.5 exactly at the undamped natural frequency.
    let fn_hz = 10_000.0;
    let wn = 2.0 * std::f64::consts::PI * fn_hz;
    let zeta = 0.2;
    let deck = format!(
        "\
* laplace resonator
vin in 0 dc 0 ac 1
e1 out 0 laplace {{v(in)}} = {{{wn2}/(s^2 + {two_zeta_wn}*s + {wn2})}}
rl out 0 1k
.end
",
        wn2 = wn * wn,
        two_zeta_wn = 2.0 * zeta * wn,
    );
    let got = ac_magnitude(&deck, "out", fn_hz);
    let expected = 1.0 / (2.0 * zeta);
    assert!(
        (got - expected).abs() / expected < 0.02,
        "resonant gain: got {got}, want {expected}"
    );

    let dc = op_voltage(&deck.replace("dc 0 ac 1", "dc 1"), "out");
    assert!((dc - 1.0).abs() < 1e-6, "resonator H(0)=1: got {dc}");
}

#[test]
fn highpass_with_feedthrough_blocks_dc_and_passes_high_frequencies() {
    // H = s/(s + wc): numerator degree equals denominator degree, so the
    // realization carries direct feedthrough d = 1.
    let deck = format!(
        "\
* laplace highpass
vin in 0 dc 1 ac 1
e1 out 0 laplace {{v(in)}} = {{s/(s+{WC})}}
rl out 0 1k
.end
"
    );
    let dc = op_voltage(&deck, "out");
    assert!(dc.abs() < 1e-6, "highpass blocks DC: got {dc}");

    let hf = ac_magnitude(&deck, "out", 100.0 * FC);
    assert!(
        (hf - 1.0).abs() < 0.01,
        "highpass passes two decades above the corner: got {hf}"
    );
    let corner = ac_magnitude(&deck, "out", FC);
    let expected = std::f64::consts::FRAC_1_SQRT_2;
    assert!(
        (corner - expected).abs() / expected < 0.01,
        "highpass corner magnitude: got {corner}, want {expected}"
    );
}

#[test]
fn pure_gain_laplace_is_a_plain_scale() {
    let deck = "\
* laplace pure gain
vin in 0 dc 1.2
e1 out 0 laplace {v(in)} = {2.5}
rl out 0 1k
.end
";
    let v = op_voltage(deck, "out");
    assert!((v - 3.0).abs() < 1e-9, "2.5 * 1.2 = 3.0: got {v}");
}

#[test]
fn g_form_matches_the_equivalent_linear_vccs() {
    let laplace = "\
* g-form laplace gain
vin in 0 dc 2
g1 0 out laplace {v(in)} = {2m}
rl out 0 1k
.op
.end
";
    let linear = "\
* linear vccs reference
vin in 0 dc 2
g1 0 out in 0 2m
rl out 0 1k
.op
.end
";
    let vl = op_voltage(laplace, "out");
    let vr = op_voltage(linear, "out");
    assert!(
        (vl - vr).abs() < 1e-9,
        "G LAPLACE pure gain must equal the linear VCCS: {vl} vs {vr}"
    );
}

/// `exp(-s*1m)/(1+s*0.2m)` in LTspice's E form: QSPICE refuses the delay
/// factor ("Can't numerically factor"), so LTspice 26.1.1 decides.
const DELAYED_LOWPASS: &str = "E1 out 0 in 0 Laplace=exp(-s*1m)/(1+s*0.2m)";

fn delayed_lowpass_value(deck: &str, node: &str, frequency: f64) -> num_complex::Complex64 {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let results = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[frequency])
        .expect("ac solves");
    let result = &results[0];
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .expect("node present");
    result.voltages[index]
}

#[test]
fn delay_factor_rotates_the_phase_without_touching_the_magnitude() {
    // LTspice 26.1.1 AC: |H| = 0.992197 at -43.162 deg at 100 Hz.
    let deck =
        format!("* delayed lowpass\nvin in 0 dc 1 ac 1\n{DELAYED_LOWPASS}\nrl out 0 1k\n.end\n");
    assert!((op_voltage(&deck, "out") - 1.0).abs() < 1e-8);
    for frequency in [100.0, 1e3, 1e4] {
        let omega = 2.0 * std::f64::consts::PI * frequency;
        let want = num_complex::Complex64::from_polar(1.0, -omega * 1e-3)
            / num_complex::Complex64::new(1.0, omega * 0.2e-3);
        let got = delayed_lowpass_value(&deck, "out", frequency);
        assert!(
            (got - want).norm() < 1e-6 * want.norm(),
            "H at {frequency} Hz: got {got}, want {want}"
        );
    }
}

#[test]
fn delay_factor_shifts_the_step_response() {
    // LTspice 26.1.1 transient: 0.392 at 1.6 ms and 0.918 at 2 ms.
    let deck = format!(
        "* delayed lowpass step\nvin in 0 pulse(0 1 0.5m 1u 1u 10 20)\n{DELAYED_LOWPASS}\nrl out 0 1k\n.end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 3e-3, 1e-6)
        .expect("transient runs");
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out present");
    let start = 0.5e-3 + 0.5e-6 + 1e-3;
    for (k, &t) in result.time.iter().enumerate() {
        let want = if t <= start {
            0.0
        } else {
            1.0 - (-(t - start) / 0.2e-3).exp()
        };
        let got = result.voltages[out][k];
        assert!((got - want).abs() < 5e-3, "t={t}: got {got}, want {want}");
    }
}

/// A delay factor's line is matched at its source and open at its far end,
/// so at DC no current flows and the output is its input with no divider.
/// Its matching resistor is noiseless, so the delay adds no noise: an ideal
/// source drives `out` from a node `vin` holds, and `out` has none.
#[test]
fn a_delay_factor_passes_dc_unscaled_and_adds_no_noise() {
    let deck = "* pure delay\nvin in 0 dc 1.234567890123 ac 1\nrin in 0 1k\n\
                E1 out 0 in 0 Laplace=exp(-s*1u)\nrl out 0 1k\n.end\n";
    let out = op_voltage(deck, "out");
    assert_eq!(out, 1.234567890123, "the delayed operating point");
    let netlist = Netlist::parse(deck).expect("deck parses");
    let noise = Engine::new(SimulationConfig::default())
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "out",
            None,
            "vin",
            &[1e3, 1e5],
            300.15,
            &rspice_core::NoAbort,
        )
        .expect("noise solves");
    for point in &noise {
        assert_eq!(
            point.output_noise_density, 0.0,
            "output noise at {} Hz",
            point.frequency
        );
    }
}

/// LTspice's HalfSlope example: the square root has no rational realization.
const HALF_SLOPE: &str = "G2 0 b a 0 Laplace=1/sqrt(1+1u*s)/(1+5n*s)**2\nR1 b 0 1";

fn assert_gains(deck: &str, frequency: f64, gains: &[(&str, f64, f64)]) {
    for &(node, re, im) in gains {
        let want = num_complex::Complex64::new(re, im);
        let got = delayed_lowpass_value(deck, node, frequency);
        assert!(
            (got - want).norm() <= 1e-12 * want.norm(),
            "V({node}) at {frequency} Hz: got {got}, want {want}"
        );
    }
}

#[test]
fn a_non_rational_laplace_is_evaluated_exactly_at_s_equal_j_omega() {
    // QSPICE 2026: the operating point takes H(0), and AC evaluates the
    // expression at s = jw on the principal branch; LTspice 26.1.1 agrees.
    let deck = format!(
        "* half slope\nV1 a 0 2 AC 1\n{HALF_SLOPE}\nE3 c 0 a 0 Laplace=sqrt(1+1u*s)\nR3 c 0 1\n.end\n"
    );
    assert!((op_voltage(&deck, "b") - 2.0).abs() < 1e-12);
    assert!((op_voltage(&deck, "c") - 2.0).abs() < 1e-12);
    for (frequency, re, im) in [
        (1e3, 9.999849956714946e-01, -3.204346053792511e-03),
        (
            159.15494309189535e3,
            7.736109125466814e-01,
            -3.29541474115111e-01,
        ),
        (1e6, 2.845334356575591e-01, -2.755134366229036e-01),
        (
            31.830988618379067e6,
            -2.493726660581564e-02,
            -2.506226465272908e-02,
        ),
    ] {
        assert_gains(&deck, frequency, &[("b", re, im)]);
    }

    // Every function, at w = 1e6 rad/s where 1u*s = j (QSPICE 2026).
    let deck = "* functions\nV1 a 0 AC 1\n\
        E1 b1 0 a 0 Laplace=(1+1u*s)**0.5\n\
        E2 b2 0 a 0 Laplace=exp(-sqrt(1u*s))\n\
        E3 b3 0 a 0 Laplace=log(1+1u*s)\n\
        E4 b4 0 a 0 Laplace=tanh(1u*s)\n\
        E5 b5 0 a 0 Laplace=pow(1+1u*s,0.5)\n\
        E6 b6 0 a 0 Laplace=cosh(sqrt(1u*s))\n\
        E7 b7 0 a 0 Laplace=1/(1+sqrt(1u*s))\n\
        E8 b8 0 a 0 Laplace=exp(-1u*s)*sqrt(1+1u*s)\n\
        E9 b9 0 a 0 Laplace=abs(1+1u*s)\n\
        E10 b10 0 a 0 Laplace=log10(1+1u*s)\n\
        E11 b11 0 a 0 Laplace=sin(1u*s)\n\
        E12 b12 0 a 0 Laplace=s**1.5/(1+1u*s)**2\n\
        .end\n";
    assert_gains(
        deck,
        159.15494309189535e3,
        &[
            ("b1", 1.09868411346781e+00, 4.550898605622273e-01),
            ("b2", 3.748528086203823e-01, -3.203156354342155e-01),
            ("b3", 3.465735902799727e-01, std::f64::consts::FRAC_PI_4),
            ("b4", 0.0, 1.557407724654902e+00),
            ("b5", 1.09868411346781e+00, 4.550898605622273e-01),
            ("b6", 9.583581328330072e-01, 4.986113866728327e-01),
            ("b7", 0.5, -2.071067811865475e-01),
            ("b8", 9.765664730707363e-01, -6.786247019135669e-01),
            ("b9", std::f64::consts::SQRT_2, 0.0),
            ("b10", 1.505149978319906e-01, 3.410940884604603e-01),
            ("b11", 0.0, 1.175201193643801e+00),
            ("b12", 3.535533905932735e+08, 3.535533905932735e+08),
        ],
    );
}

#[test]
fn a_non_rational_laplace_refuses_the_transient_by_name() {
    // QSPICE 2026: "G2: Can't numerically factor this Laplace expression."
    let deck = format!("* half slope\nV1 a 0 PULSE(0 1 0 1n 1n 5u 10u)\n{HALF_SLOPE}\n.end\n");
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 30e-6, 30e-9)
        .expect_err("the transient is refused");
    match &error {
        rspice_core::SimulationError::UnsupportedCapability(refusal) => {
            assert_eq!(refusal.capability, "analysis.laplace.non_rational");
        }
        other => panic!("expected a capability refusal, got {other}"),
    }
    let text = error.to_string();
    assert!(
        text.contains("'G2'") && text.contains("sqrt(1+1u*s)"),
        "{text}"
    );

    // Unbounded at s = 0: no operating point, as for the integrator 1/s.
    // (QSPICE answers NaN, LTspice 0.)
    let deck = "* inverse root\nV1 a 0 2 AC 1\nE2 b 0 a 0 Laplace=1/sqrt(s)\nR1 b 0 1\n.end\n";
    let error = Netlist::parse(deck).expect_err("refused").to_string();
    assert!(
        error.contains("LAPLACE source 'E2'") && error.contains("s = 0"),
        "{error}"
    );
}

/// `source` between the input `p` and the output `q` of a subcircuit whose
/// `FC` is 500 Hz unless an instance sets it, 1 kHz on `X1`.
fn laplace_subcircuit(source: &str) -> String {
    format!(
        "* laplace in a subcircuit\n\
         V1 a 0 DC 1 AC 1\n\
         X1 a b lp FC=1k\n\
         X2 a c lp\n\
         Rb b 0 1k\nRc c 0 1k\n\
         .subckt lp p q FC=500 GAIN=1\n\
         .param TAU={{1/(2*pi*FC)}} PEAK={{max(1,2)}}\n\
         {source}\n\
         .ends\n.end\n"
    )
}

/// The gain `1/(1 + jf/fc)` of a one-pole low-pass filter.
fn one_pole(frequency: f64, corner: f64) -> num_complex::Complex64 {
    num_complex::Complex64::new(1.0, frequency / corner).inv()
}

#[test]
fn a_laplace_source_in_a_subcircuit_takes_each_instances_parameters() {
    for source in [
        "E1 q 0 LAPLACE {V(p)} = {1/(1+s*TAU)}",
        "E1 q 0 LAPLACE {V(p)} = {1/(1+s/(2*3.141592653589793*FC))}",
        "E1 q 0 LAPLACE {GAIN*V(p)} = {GAIN/(1+s*{TAU})}",
        "E1 q 0 p 0 Laplace=1/(1+s*{TAU})",
        "E1 q 0 p 0 Laplace={1/(1+s*TAU)}",
        "E1 q 0 p 0 Laplace=1/(1+s*{TAU*min(PEAK,1)})",
        "G1 0 q LAPLACE {V(p)} = {1m/(1+s*TAU)}",
        "G1 0 q LAPLACE {V(p)} = {0.5m/(1+s*TAU)} M={2*GAIN}",
        "G1 0 q p 0 Laplace=1m/(1+s*TAU)",
    ] {
        let deck = laplace_subcircuit(source);
        for (node, corner) in [("b", 1e3), ("c", 500.0)] {
            let got = delayed_lowpass_value(&deck, node, 1e3);
            let want = one_pole(1e3, corner);
            assert!(
                (got - want).norm() < 1e-9,
                "{source}: V({node}) is {got}, want {want}"
            );
        }
    }
}

/// An expression that is not rational in `s` is evaluated at `s = jw` for
/// each instance: `1/sqrt(1 + jf/fc)` here.
#[test]
fn a_non_rational_laplace_in_a_subcircuit_takes_each_instances_parameters() {
    for source in [
        "E1 q 0 LAPLACE {V(p)} = {1/sqrt(1+s*TAU)}",
        "G1 0 q p 0 Laplace=1m/sqrt(1+s*{TAU})",
    ] {
        let deck = laplace_subcircuit(source);
        for (node, corner) in [("b", 1e3), ("c", 500.0)] {
            let got = delayed_lowpass_value(&deck, node, 1e3);
            let want = one_pole(1e3, corner).sqrt();
            assert!(
                (got - want).norm() < 1e-9,
                "{source}: V({node}) is {got}, want {want}"
            );
        }
    }
}

/// A delay `exp(-s*T)` reads the instance too: 0.25 ms at 1 kHz is a
/// quarter turn.
#[test]
fn a_laplace_delay_in_a_subcircuit_takes_the_instances_value() {
    let deck = "* delay\nV1 a 0 AC 1\nX1 a b wait T=0.25m\nRb b 0 1k\n\
                .subckt wait p q T=1m\nE1 q 0 LAPLACE {V(p)} = {exp(-s*T)}\n.ends\n.end\n";
    let got = delayed_lowpass_value(deck, "b", 1e3);
    assert!(
        (got - num_complex::Complex64::new(0.0, -1.0)).norm() < 1e-9,
        "{got}"
    );
}

/// The corner goes down two levels: the outer instance's 100 Hz is doubled
/// for its first filter, and the second keeps the inner default.
#[test]
fn a_laplace_parameter_passes_down_two_levels() {
    let deck = "* nested\nV1 a 0 AC 1\nX1 a b c outer FO=100\nRb b 0 1k\nRc c 0 1k\n\
                .subckt outer p q r FO=1\nXa p q lp FC={2*FO}\nXb p r lp\n.ends\n\
                .subckt lp p q FC=500\nE1 q 0 LAPLACE {V(p)} = {1/(1+s/(2*3.141592653589793*FC))}\n\
                .ends\n.end\n";
    for (node, corner) in [("b", 200.0), ("c", 500.0)] {
        let got = delayed_lowpass_value(deck, node, 1e3);
        assert!(
            (got - one_pole(1e3, corner)).norm() < 1e-9,
            "V({node}) is {got}"
        );
    }
}

/// A deck may declare the parameter after the card, as it may for a
/// resistor.
#[test]
fn a_laplace_source_reads_a_parameter_declared_after_it() {
    let deck = "* later\nV1 a 0 AC 1\nE1 b 0 LAPLACE {V(a)} = {1/(1+s*TAU)}\nRb b 0 1k\n\
                .param TAU={1/(2*pi*1k)}\n.end\n";
    let got = delayed_lowpass_value(deck, "b", 1e3);
    assert!((got - one_pole(1e3, 1e3)).norm() < 1e-9, "{got}");
}

#[test]
fn a_laplace_error_in_a_subcircuit_names_the_card_and_the_instance() {
    let refusal = |source: &str| {
        let deck = laplace_subcircuit(source);
        let netlist = Netlist::parse(&deck).expect("the body reads");
        Engine::new(SimulationConfig::default())
            .run_ac(&netlist, &[1e3])
            .expect_err("no instance can realize it")
            .to_string()
    };
    let error = refusal("E1 q 0 LAPLACE {V(p)} = {1/(1+s*TAUX)}");
    for part in ["line 9", "'X1'", "'E1'", "'TAUX'"] {
        assert!(error.contains(part), "{part}: {error}");
    }
    let error = refusal("E1 q 0 LAPLACE {V(p)} = {1/(FC-1000)}");
    for part in ["line 9", "'X1'", "'E1'", "division by zero"] {
        assert!(error.contains(part), "{part}: {error}");
    }
    // What is wrong whatever the values are is refused as the body is read.
    for source in [
        "E1 q 0 LAPLACE {V(p)} = {1/(1+s*TAU}",
        "E1 q 0 LAPLACE {V(p)} = {erf(s*TAU)}",
    ] {
        let error = Netlist::parse(&laplace_subcircuit(source))
            .expect_err("the expression is malformed")
            .to_string();
        assert!(
            error.contains("line 9") && error.contains("'E1'"),
            "{error}"
        );
    }
}
