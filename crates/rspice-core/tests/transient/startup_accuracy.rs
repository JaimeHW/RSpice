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
