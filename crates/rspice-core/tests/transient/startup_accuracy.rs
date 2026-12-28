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
fn coupled_startup_keeps_every_windings_mutual_flux() {
    // Opposing currents in a pair see L-M. The signed common mode of
    // three windings sees L+2|M|, with two mutual terms per winding.
    for (method, signs, drive, couplings, factor) in [
        ("gear", &[1., -1.][..], 1., "K12 L1 L2 0.5", 0.5),
        (
            "trap",
            &[1., 1., -1.][..],
            2.,
            "K12 L1 L2 0.625\nK13 L1 L3 -0.625\nK23 L2 L3 -0.625",
            2.25,
        ),
    ] {
        let mut deck = String::from("* coupled startup\n");
        for (index, sign) in signs.iter().enumerate() {
            let i = index + 1;
            let source = sign * drive;
            let initial = sign * (drive - 1.) / 50.;
            deck.push_str(&format!(
                "V{i} x{i} 0 {source}\nR{i} x{i} a{i} 50\nL{i} a{i} 0 0.5n IC={initial}\n"
            ));
        }
        let netlist = Netlist::parse(&format!(
            "{deck}{couplings}\n.options method={method} reltol=1e-6 abstol=1e-14 vntol=1e-9\n\
             .tran 0 100n\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&netlist, 1e-7, 1e-9).unwrap();
        for (index, sign) in signs.iter().enumerate() {
            let name = format!("L{}", index + 1);
            let current = result.try_branch_current_waveform_named(&name).unwrap();
            for (&t, &i) in result.time.iter().zip(current) {
                let expected = sign * (drive - (-t / (factor * 1e-11)).exp());
                assert!(
                    (50. * i - expected).abs() < 5e-4,
                    "{name} at {t:e}: 50*{i} vs {expected} for {couplings}"
                );
            }
        }
    }
}

#[test]
fn matched_line_startup_resolves_initial_charge_and_flux() {
    // The matched source absorbs every returning wave. Its loaded end
    // follows the same 10 ps exponential as a local 50 ohm source, even
    // after the first wave arrives. The original trial was one whole tau.
    for line in [
        "T1 near 0 far 0 Z0=50 TD=1n",
        "O1 near 0 far 0 through\n.model through ltra r=0.05 c=20p len=0",
    ] {
        for (method, load, drive) in [
            ("trap", "C1 far 0 0.2p\n.ic V(far)=0", 1.),
            ("gear", "L1 far 0 0.5n IC=20m", 2.),
        ] {
            let netlist = Netlist::parse(&format!(
                "* matched line\nVin x 0 {drive}\nRs x near 50\n{line}\n{load}\n\
                 .options method={method} reltol=1e-6 abstol=1e-14 vntol=1e-9\n.tran 0 100n\n.end"
            ))
            .unwrap();
            let result = Engine::default().run_tran(&netlist, 1e-7, 1e-9).unwrap();
            let (state, scale) = if load.starts_with('C') {
                (result.try_voltage_waveform_named("far").unwrap(), 1.)
            } else {
                (result.try_branch_current_waveform_named("L1").unwrap(), 50.)
            };
            assert!(result.time[1] < 1e-11, "{line} {load}");
            for (&t, &value) in result.time.iter().zip(state) {
                let expected = drive - (-t / 1e-11).exp();
                let actual = scale * value;
                assert!(
                    (actual - expected).abs() < 5e-4,
                    "{line} {load} at {t:e}: {actual} vs {expected}"
                );
            }
        }
    }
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

/// The trapezoid leaves the current of a capacitor that has settled beside a
/// slower one alternating about its true value. That is no curvature: read as
/// one, it held this ladder's steps down for the rest of the run, at 21,825
/// points for the thousand its maximum step asks for and no more accuracy.
#[test]
fn a_settled_capacitors_ripple_does_not_hold_the_step_down() {
    let deck = Netlist::parse(
        "* RC ladder
C1 a 0 1p
R1 a b 100
C2 b 0 1p
R2 b c 100
C3 c 0 1p
R3 c 0 1
C4 d 0 1n
R4 d c 100k
.ic v(a)=1 v(b)=0 v(c)=0 v(d)=1
.tran 1n 1m
.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 1e-3, 1e-6).unwrap();
    assert!(result.time.len() <= 2_000, "{} points", result.time.len());
    // The slow capacitor discharges through 100k and the ladder's 1 ohm.
    let slow = result.try_voltage_waveform_named("d").unwrap();
    for (t, v) in result.time.iter().zip(slow) {
        let exact = (-t / (1e-9 * 100_001.0)).exp();
        assert!((v - exact).abs() <= 1e-4, "{v} for {exact} at {t:e}");
    }
}

/// An `.ic` the operating point meets anyway leaves a run of logic no longer:
/// it once put this run under a step rule of linear circuits, and took it from
/// 1,042 points to 627,980.
#[test]
fn an_initial_condition_does_not_make_a_logic_chain_crawl() {
    let points = |ic: &str| {
        let deck = Netlist::parse(&format!(
            "* CMOS chain
VDD vdd 0 3.3
VIN n0 0 PULSE(0 3.3 0.1n 50p 50p 1n 10n)
.subckt inv a y vdd
MP y a vdd vdd pm W=4u L=0.5u
MN y a 0 0 nm W=2u L=0.5u
CL y 0 10f
.ends
X1 n0 n1 vdd inv
X2 n1 n2 vdd inv
X3 n2 n3 vdd inv
X4 n3 n4 vdd inv
.model nm NMOS(LEVEL=1 VTO=0.7 KP=110u GAMMA=0.4 LAMBDA=0.04 PHI=0.7 TOX=10n CGSO=200p CGDO=200p)
.model pm PMOS(LEVEL=1 VTO=-0.8 KP=50u GAMMA=0.5 LAMBDA=0.05 PHI=0.8 TOX=10n CGSO=200p CGDO=200p)
{ic}
.tran 10p 3n
.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 3e-9, 10e-12).unwrap();
        assert_eq!(result.time.last(), Some(&3e-9));
        result.time.len()
    };
    let (free, held) = (points(""), points(".ic v(n4)=0"));
    assert!(held <= 2 * free, "{held} points with .ic, {free} without");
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
    // Check the seam and the same physical query even if a proposed
    // step would have crossed the stop and needed a forced landing.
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
