use rspice_core::{Engine, Netlist};

const TIGHT: &str = ".options reltol=1e-6 trtol=0.1 abstol=1e-15 vntol=1e-9";
const STOP: f64 = 1e-3;
const TAU: f64 = 1e-9;

#[test]
fn first_accepted_step_resolves_discharge_instead_of_skipping_the_transient() {
    for (components, flags) in [
        ("C1 a 0 1p\n.IC V(a)=1", ""),
        ("C1 a 0 1p IC=1", "UIC"),
        ("C1 a 0 1p\n.IC V(a)=1\nD1 b 0 D\nR2 b 0 1k\n.model D D", ""),
        ("C1 a 0 1p\nC2 b 0 1u\nR2 b 0 1k\n.IC V(a)=1 V(b)=1", ""),
    ] {
        for options in ["", TIGHT] {
            let deck = Netlist::parse(&format!(
                "* stiff startup\n{components}\nR1 a 0 1k\n{options}\n.tran 0 1m {flags}\n.end"
            ))
            .unwrap();
            let result = Engine::default()
                .run_tran(&deck, STOP, STOP / 1024.)
                .unwrap();
            let v = result.try_voltage_waveform_named("a").unwrap();
            let t = result.time[1];
            let expected = (-t / TAU).exp();
            assert_eq!(result.time[0], 0.);
            assert!((v[0] - 1.).abs() < 1e-6, "{components}: initial {}", v[0]);
            assert!(
                (v[1] - expected).abs() <= (0.02 * expected).max(1e-6),
                "{components} {options} first h={t:e} V={} vs {expected}",
                v[1]
            );
            // The first candidate is 9.765625 ns, nearly ten time constants.
            assert!(t < TAU);
            assert_eq!(result.time.last(), Some(&STOP));
        }
    }
}

#[test]
fn inductor_initial_current_decays_on_the_dual_rl_scale() {
    let deck =
        Netlist::parse("* current startup\nL1 a 0 1u IC=1m\nR1 a 0 1k\n.tran 0 1m\n.end").unwrap();
    let result = Engine::default()
        .run_tran(&deck, STOP, STOP / 1024.)
        .unwrap();
    let i = result.try_branch_current_waveform_named("L1").unwrap();
    assert!((i[0] - 1e-3).abs() < 1e-10);
    let t = result.time[1];
    let want = 1e-3 * (-t / TAU).exp();
    assert!(
        t < TAU && (i[1] - want).abs() < 0.02 * want,
        "h={t:e}, i={} vs {want}",
        i[1]
    );
}

#[test]
fn uncharged_rc_responds_to_dc_at_startup() {
    let deck = Netlist::parse(
        "* DC-driven charging
V1 in 0 1
R1 in a 1k
C1 a 0 1p IC=0
.tran 0 1m UIC
.end",
    )
    .unwrap();
    let result = Engine::default()
        .run_tran(&deck, STOP, STOP / 1024.)
        .unwrap();
    let v = result.try_voltage_waveform_named("a").unwrap();
    let t = result.time[1];
    let expected = -(-t / TAU).exp_m1();
    assert_eq!(v[0], 0.);
    assert!(
        t < TAU && (v[1] - expected).abs() <= (0.02 * expected).max(1e-6),
        "h={t:e} V={} vs {expected}",
        v[1]
    );
}

#[test]
fn rc_decay_values_charge_and_energy_follow_the_accepted_mesh() {
    use rspice_core::analysis::evaluate_tran_measurements;
    const MEAS: &str = ".meas tran charge INTEG I(R1)\n.meas tran dis INTEG I(C1)\n.meas tran first FIND V(a) AT=1n\n.meas tran power INTEG (V(a)*I(R1))";
    for (step, options, force) in [
        ("0 1m", "", false),
        ("1p 1m 0 1u", "", false),
        ("1p 1m 0 1u", "", true),
        ("0 1m", TIGHT, false),
        ("1p 1m 0 1u", TIGHT, false),
        ("1u 1m 0 1u", TIGHT, false),
    ] {
        let max_step = if step.starts_with('0') {
            STOP / 1024.
        } else {
            1e-6
        };
        let extra = if force {
            "V2 b 0 PWL(0 0 1n 0 2n 1)"
        } else {
            ""
        };
        let make = |meas| {
            Netlist::parse(&format!(
            "* RC decay\nC1 a 0 1p\nR1 a 0 1k\n.IC V(a)=1\n{extra}\n{options}\n.tran {step}\n{meas}\n.end"
        )).unwrap()
        };
        let deck = make(MEAS);
        let engine = Engine::default();
        let result = engine.run_tran(&deck, STOP, max_step).unwrap();
        let v = result.try_voltage_waveform_named("a").unwrap();
        let at = result.time.partition_point(|t| *t < TAU);
        if force {
            assert_eq!(result.time[at], TAU);
        }
        let exact = [1e-12, -1e-12, (-1.0_f64).exp(), 0.5e-12];
        let measurements = evaluate_tran_measurements(&deck, &result);
        let values = measurements
            .iter()
            .map(|m| m.value.unwrap())
            .collect::<Vec<_>>();
        assert_eq!(values.len(), exact.len());
        for (measurement, (value, want)) in measurements.iter().zip(values.iter().zip(exact)) {
            assert!(
                (value / want - 1.).abs() <= 0.02,
                "{step} {options} force={force} {measurement:?} vs {want:e} bracket {:?} {:?}",
                &result.time[at - 1..=at],
                &v[at - 1..=at]
            );
        }
        if options.is_empty() && !force {
            let raw = engine.run_tran(&make(""), STOP, max_step).unwrap();
            assert_eq!(result.time, raw.time);
            assert_eq!(v, raw.try_voltage_waveform_named("a").unwrap());
        }
    }
}

#[test]
fn restarting_on_an_accepted_rc_step_keeps_the_interpolation_control() {
    use rspice_core::{NoAbort, engine::TransientStartupMode};
    let deck =
        Netlist::parse("* RC restart\nC1 a 0 1p\nR1 a 0 1k\n.IC V(a)=1\n.tran 0 1m\n.end").unwrap();
    let engine = Engine::default();
    let max_step = STOP / 1024.;
    let full = engine.run_tran(&deck, STOP, max_step).unwrap();
    let index = full.time.partition_point(|t| *t < TAU) - 1;
    let (first, end) = engine
        .run_tran_checkpointed_at_with_startup_mode_and_abort(
            &deck,
            (STOP, max_step),
            full.time[index],
            TransientStartupMode::OperatingPoint,
            &NoAbort,
        )
        .unwrap();
    let checkpoint = end.into_checkpoint().unwrap();
    let (later, _) = engine
        .run_tran_resume_with_abort(&deck, &checkpoint, STOP, max_step, &NoAbort)
        .unwrap();
    // A checkpoint forces a landing, so the controller restarts its
    // growth ramp. Check the seam and the same physical query on both
    // meshes, without requiring identical intermediate step sizes.
    let resumed = later.try_voltage_waveform_named("a").unwrap();
    assert_eq!(later.time[0], full.time[index]);
    assert_eq!(
        Some(&resumed[0]),
        first.try_voltage_waveform_named("a").unwrap().last()
    );
    let expected = (-later.time[0] / TAU).exp();
    assert!((resumed[0] / expected - 1.).abs() <= 0.02);
    assert_eq!(later.time.last(), Some(&STOP));
    let j = later.time.partition_point(|t| *t < TAU);
    let w = (TAU - later.time[j - 1]) / (later.time[j] - later.time[j - 1]);
    let v = resumed[j - 1] + w * (resumed[j] - resumed[j - 1]);
    assert!(
        (v / (-1.0_f64).exp() - 1.).abs() <= 0.02,
        "resumed RC at 1ns: {v}"
    );
}

#[test]
fn small_rc_and_rl_decays_keep_the_absolute_error_budget() {
    // Start at 100 times VNTOL or ABSTOL. Near one time constant, a
    // tenfold relaxation of the absolute term can dominate interpolation.
    for (card, initial, absolute) in [
        ("C1 a 0 1p IC=100u", 1e-4, 1e-6),
        ("L1 a 0 1u IC=100p", 1e-10, 1e-12),
    ] {
        let deck = Netlist::parse(&format!(
            "* small decay\n{card}\nR1 a 0 1k\n.tran 0 1m UIC\n.end"
        ))
        .unwrap();
        let result = Engine::default()
            .run_tran(&deck, STOP, STOP / 1024.)
            .unwrap();
        let values = if card.starts_with('C') {
            result.try_voltage_waveform_named("a").unwrap()
        } else {
            result.try_branch_current_waveform_named("L1").unwrap()
        };
        let j = result.time.partition_point(|t| *t < TAU);
        let w = (TAU - result.time[j - 1]) / (result.time[j] - result.time[j - 1]);
        let at_tau = values[j - 1] + w * (values[j] - values[j - 1]);
        let want = initial * (-1.0_f64).exp();
        assert!(
            (at_tau - want).abs() <= 0.02 * want + absolute,
            "{card} at tau: {at_tau:e} vs {want:e}"
        );
    }
}
