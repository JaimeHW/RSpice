use super::{Complex64, Engine, F0, Netlist, SimulationConfig, operator_deck};
use rspice_core::NoAbort;
use rspice_core::analysis::quasi_periodic::{QuasiPeriodicSolveConfig, SpectralEnvelopeMethod};
use rspice_core::engine::{EnvelopeCarrierBasis, EnvelopeSourceSide, SpectralEnvelopeConfig};

const STEP: f64 = 0.5e-6;
const RATE: f64 = 2e5;

fn slow_ramp(test: &str, expression: &str) -> (String, Netlist) {
    let (path, deck) = operator_deck(test, "SIN(0 1 1meg)", &format!("({expression})"));
    let deck = deck.replace("V1 in 0", "VM mid 0 PWL(0 0 4u 0.8)\nV1 in mid");
    (path, Netlist::parse(&deck).unwrap())
}

fn config() -> SpectralEnvelopeConfig {
    SpectralEnvelopeConfig {
        carrier: EnvelopeCarrierBasis::Periodic {
            frequency_hz: F0,
            harmonics: 3,
            samples: 13,
        },
        solver: QuasiPeriodicSolveConfig {
            relative_tolerance: 1e-9,
            ..Default::default()
        },
        source_tones: Vec::new(),
        modulation_sources: vec!["VM".to_owned()],
        stop_time: 4. * STEP,
        source_time_step: STEP,
    }
}

fn check_slow_lines(
    test: &str,
    expression: &str,
    expected: impl Fn(usize, Complex64) -> [Complex64; 2],
) {
    let (path, netlist) = slow_ramp(test, expression);
    let engine = Engine::new(SimulationConfig::default());
    let mut prepared = engine
        .prepare_spectral_envelope_with_abort(&netlist, config(), &NoAbort)
        .unwrap();
    let row = prepared
        .node_names()
        .iter()
        .position(|n| n.eq_ignore_ascii_case("out"))
        .unwrap();
    let mut state = prepared
        .initialize_with_abort(0., EnvelopeSourceSide::Published, None, &NoAbort)
        .unwrap();
    for i in 1..=4 {
        state = prepared
            .step_with_abort(
                &state,
                i as f64 * STEP,
                SpectralEnvelopeMethod::BackwardEuler,
                EnvelopeSourceSide::Published,
                &NoAbort,
            )
            .unwrap();
        let jw = Complex64::new(0., std::f64::consts::TAU * F0);
        for (k, want) in expected(i, jw).into_iter().enumerate() {
            let line = state.grid().index_of(&[k as i32]).unwrap();
            let actual = state.spectra()[row][line];
            assert!(
                (actual - want).norm() < 1e-7,
                "{test} step {i}, k={k}: {actual} vs {want}"
            );
        }
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn runtime_envelope_carries_charge_and_derivative_history_in_slow_time() {
    // x = a(t) + sin(phi), a' = RATE.  A carrier-only derivative
    // misses the DC slope and its contribution to the first sideband.
    check_slow_lines("env_charge", "0.5*V(in)+ddt(1e-7*V(in))", |i, jw| {
        let a = RATE * STEP * i as f64;
        [
            Complex64::from(0.5 * a + 1e-7 * RATE),
            Complex64::new(0., -0.5) * (0.5 + 1e-7 * jw),
        ]
    });
    check_slow_lines("env_derivative", "V(in)*ddt(1e-7*V(in))", |i, jw| {
        let a = RATE * STEP * i as f64;
        [
            Complex64::from(1e-7 * a * RATE),
            Complex64::new(0., -0.5e-7) * (RATE + a * jw),
        ]
    });
}

#[test]
fn runtime_envelope_integrates_slow_bias_after_the_initial_carrier() {
    check_slow_lines("env_integral", "1e6*idt(V(in),2.5e-7)", |i, jw| {
        // Backward Euler integrates a ramp by its right endpoints.
        let sum = (i * (i + 1) / 2) as f64;
        [
            Complex64::from(0.25 + 1e6 * RATE * STEP * STEP * sum),
            Complex64::new(0., -0.5e6) / jw,
        ]
    });
}

#[test]
fn runtime_envelope_refuses_unrepresented_history_by_name() {
    for (case, expr, reason) in [
        ("delay", "absdelay(V(in),1e-7)", "absdelay"),
        ("clock", "sin(6.283185307179586e6*$abstime)", "$abstime"),
        (
            "filter",
            "laplace_nd(V(in),'{1.0},'{1.0,1e-7,1e-14})",
            "laplace_nd",
        ),
    ] {
        let (path, netlist) = slow_ramp(&format!("env_{case}"), expr);
        let error = match Engine::new(SimulationConfig::default())
            .prepare_spectral_envelope_with_abort(&netlist, config(), &NoAbort)
        {
            Ok(_) => panic!("{case} should be refused"),
            Err(error) => error.to_string(),
        };
        assert!(
            error.to_lowercase().contains("xva") && error.contains(reason),
            "{error}"
        );
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn runtime_continuation_seeds_phase_zero_charge_and_integral_output() {
    use super::{CAPACITOR, HbConfig, two_terminal};
    use rspice_core::engine::HbEnvelopeStateGuarantee;
    let (cap_path, card) = two_terminal("env_restart", CAPACITOR);
    let rc = format!(
        "* capacitor starts with a nonzero voltage\nV1 in 0 SIN(0 1 1meg)\nR1 in out 1k\nXC out 0 va_hb_capacitor c=1n\n{card}\n.end\n"
    );
    let (path, mixed) = operator_deck(
        "env_restart_ops",
        "SIN(0 1 1meg)",
        "(1e6*idt(V(in),2.5e-7) + V(in)*ddt(1e-7*V(in)))",
    );
    let engine = Engine::new(SimulationConfig::default());
    for (deck, passive) in [(rc, true), (mixed, false)] {
        let netlist = Netlist::parse(&deck).unwrap();
        let result = engine
            .run_envelope_with_abort(
                &netlist,
                HbConfig::new(F0).with_harmonics(4),
                &[],
                1.0 / F0,
                1.0 / (F0 * 500.),
                &NoAbort,
            )
            .unwrap();
        assert_eq!(
            result.guarantee(),
            HbEnvelopeStateGuarantee::ExpressionChargeRestartV1
        );
        let transient = result.continued_transient();
        let output = transient.try_voltage_waveform_named("out").unwrap();
        assert!(output.len() >= 500);
        for (&time, &actual) in transient.time.iter().zip(output) {
            let omega = std::f64::consts::TAU * F0;
            let (sin, cos) = (omega * time).sin_cos();
            let expected = if passive {
                let wrc = omega * 1e-6;
                (sin - wrc * cos) / (1. + wrc * wrc)
            } else {
                0.25 + 1e6 * (1. - cos) / omega + 1e-7 * omega * sin * cos
            };
            assert!(
                (actual - expected).abs() < 0.01,
                "passive={passive}, time={time}, {actual} vs {expected}"
            );
        }
    }
    let _ = std::fs::remove_file(cap_path);
    let _ = std::fs::remove_file(path);
}

#[test]
fn runtime_continuation_names_missing_histories() {
    use super::HbConfig;
    let (path, netlist) = slow_ramp("env_restart_delay", "absdelay(V(in),1e-7)");
    let error = Engine::new(SimulationConfig::default())
        .run_hb_envelope_continuation_state_with_abort(
            &netlist,
            HbConfig::new(F0).with_harmonics(4),
            &["VM".into()],
            &NoAbort,
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("absdelay") && error.to_lowercase().contains("xva"),
        "{error}"
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn runtime_envelope_advances_one_pole_and_its_feedthrough() {
    for (test, expr, zero) in [
        ("env_pole", "laplace_nd(V(in),'{1.0},'{1.0,1e-7})", 0.0),
        (
            "env_zero",
            "laplace_nd(V(in),'{1.0,5e-8},'{1.0,1e-7})",
            5e-8,
        ),
    ] {
        check_slow_lines(test, expr, |i, jw| {
            // (1+τs)y=(1+zs)u under backward Euler in slow time.
            let mut y = 0.;
            for m in 1..=i {
                let u = RATE * STEP * m as f64;
                y = (STEP * (u + zero * RATE) + 1e-7 * y) / (STEP + 1e-7);
            }
            [
                Complex64::from(y),
                Complex64::new(0., -0.5) * (1. + zero * jw) / (1. + 1e-7 * jw),
            ]
        });
    }
}

#[test]
fn runtime_continuation_reconstructs_one_pole_state_before_transient() {
    use super::HbConfig;
    let (path, deck) = operator_deck(
        "env_restart_pole",
        "SIN(0.3 1 1meg)",
        "laplace_nd(V(in),'{1.0,5e-8},'{1.0,1e-7})",
    );
    let netlist = Netlist::parse(&deck.replace("DC 0 SIN", "DC 0.3 SIN")).unwrap();
    let result = Engine::new(SimulationConfig::default())
        .run_envelope_with_abort(
            &netlist,
            HbConfig::new(F0).with_harmonics(4),
            &[],
            1.0 / F0,
            1.0 / (F0 * 500.),
            &NoAbort,
        )
        .unwrap();
    let tran = result.continued_transient();
    let output = tran.try_voltage_waveform_named("out").unwrap();
    let omega = std::f64::consts::TAU * F0;
    let gain = Complex64::new(1., omega * 5e-8) / Complex64::new(1., omega * 1e-7);
    assert!(output.len() >= 500);
    for (&t, &actual) in tran.time.iter().zip(output) {
        let (sin, cos) = (omega * t).sin_cos();
        let expected = 0.3 + gain.re * sin + gain.im * cos;
        assert!(
            (actual - expected).abs() < 0.01,
            "time={t}, {actual} vs {expected}"
        );
    }
    let _ = std::fs::remove_file(path);
}
