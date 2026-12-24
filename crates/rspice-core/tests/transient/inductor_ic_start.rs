//! A winding's `IC=` holds its current through the initial-condition solve,
//! where it is a current source and a capacitor with no IC is open. A node
//! only those reach has nothing that sets its voltage there; its capacitor
//! starts where `UIC` starts it, at 0 V, and the run says so once.

use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect, TransientResult};
use rspice_core::netlist::Netlist;
use rspice_core::notice::{EngineNotice, NoticeCollector};

const I0: f64 = 1e-3;

#[test]
fn a_voltage_ic_across_a_bias_short_uses_a_milliohm_tie() {
    for (source, winding, hint, expected) in [
        ("", "L1 a 0 1m", ".ic V(a)=1", 1000.),
        ("", "L1 a 0 1m", ".ic V(a)=-1", -1000.),
        ("", "L1 0 a 1m", ".ic V(a)=1", -1000.),
        ("R2 b 0 1k", "L1 b a 1m", ".ic V(a,b)=1", -1000.),
        ("V1 b 0 2", "L1 a b 1m", ".ic V(a)=1", -1000.),
        ("", "L1 a b 1m\nL2 b 0 1m", ".ic V(a)=1", 1000.),
        ("R2 b 0 2", "L1 a b 1m", ".ic V(a)=1", 0.5),
        ("", "L1 a 0 1m Rser=2", ".ic V(a)=1", 0.5),
        ("", "L1 a 0 1m", ".ic V(a)=0", 0.),
    ] {
        let deck = format!(
            "* inductor bias\n{source}\n{winding}\nC1 a 0 1n\nR1 a 0 10Meg\n{hint}\n.tran 10n 100n 0 10n\n.end\n"
        );
        let result = run(&deck, SpiceDialect::BestAvailable, 100e-9, 10e-9);
        let current = result.branch_currents[branch(&result, "l1")][0];
        assert!(
            (current - expected).abs() < 1e-6,
            "{deck} current={current}"
        );
    }
}

#[test]
fn voltage_and_winding_current_can_both_be_initialized() {
    for (current, mode) in [("IC=0", ""), ("IC=0", "UIC"), ("", "UIC")] {
        let deck = format!(
            "* LC\nL1 a 0 1m {current}\nC1 a 0 1n\nR1 a 0 10Meg\n.ic V(a)=1\n.tran 10n 8u 0 10n {mode}\n.end\n"
        );
        let result = run(&deck, SpiceDialect::BestAvailable, 8e-6, 10e-9);
        let v = &result.voltages[node(&result, "a")];
        let i = &result.branch_currents[branch(&result, "l1")];
        assert!((v[0] - 1.).abs() < 1e-12 && i[0].abs() < 1e-12);
        assert!(v.iter().all(|x| x.abs() <= 1.001));
        assert!(i.iter().all(|x| x.abs() <= 1.001e-3));
    }
}

#[test]
fn implicit_differential_hold_matches_explicit_ic_and_preserves_summed_kcl() {
    for ic in [0., 0.25] {
        let explicit = run(
            &format!("* explicit\nL1 a 0 1m IC=1m\nC1 a x 1u\nR1 x 0 1k\n.IC V(a,x)={ic}\n.end\n"),
            SpiceDialect::BestAvailable,
            20e-9,
            1e-9,
        );
        for devices in [
            format!("L1 a 0 1m IC=1m\nC1 a x 1u IC={ic}\nR1 x 0 1k"),
            format!("R1 x 0 1k\nC1 x a 1u IC={}\nL1 a 0 1m IC=1m", -ic),
        ] {
            let result = run(
                &format!("* implicit\n{devices}\n.end\n"),
                SpiceDialect::BestAvailable,
                20e-9,
                1e-9,
            );
            let a = &result.voltages[node(&result, "a")];
            let x = &result.voltages[node(&result, "x")];
            let i = &result.branch_currents[branch(&result, "l1")];
            assert!((a[0] + 1. - ic).abs() < 1e-10 && (x[0] + 1.).abs() < 1e-10);
            assert!((i[0] - I0).abs() < 1e-14);
            assert_eq!(result.time, explicit.time);
            for k in 0..i.len() {
                assert!((x[k] / 1000. + i[k]).abs() < 1e-10);
                assert!((a[k] - explicit.voltages[node(&explicit, "a")][k]).abs() < 1e-7);
                assert!((x[k] - explicit.voltages[node(&explicit, "x")][k]).abs() < 1e-7);
            }
        }
    }
}

#[test]
fn multiple_implicit_holds_restore_charge_on_resume() {
    use rspice_core::engine::TransientStartupMode;
    let deck = Netlist::parse("* two holds\nL1 a 0 1m IC=1m\nL2 b 0 1m IC=2m\nC1 a b 1u IC=0.25\nC2 b x 1u IC=-0.5\nR1 x 0 1k\n.end\n").unwrap();
    let engine = Engine::default();
    let (full, saved) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &deck,
            20e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &[10e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let (resumed, _) = engine
        .run_tran_resume_with_abort(
            &deck,
            &saved[0].checkpoint,
            20e-9,
            1e-9,
            &rspice_core::NoAbort,
        )
        .unwrap();
    for (name, initial) in [("a", -3.25), ("b", -3.5), ("x", -3.)] {
        let waveform = &full.voltages[node(&full, name)];
        assert!(
            (waveform[0] - initial).abs() < 1e-10,
            "{name} = {}",
            waveform[0]
        );
        assert_eq!(
            &waveform[waveform.len() - resumed.time.len()..],
            resumed.voltages[node(&resumed, name)]
        );
    }
}

#[test]
fn conflicting_initial_voltage_on_a_redundant_hold_is_named() {
    for (other, name) in [
        ("C2 a x 1u IC=0.5", "C2"),
        ("C2 a b 1u IC=0.5\nV1 b x 1", "V1"),
    ] {
        let deck = Netlist::parse(&format!(
            "* contradictory loop\nL1 a 0 1m IC=1m\nC1 a x 1u IC=0\nR1 x 0 1k\n{other}\n.end\n"
        ))
        .unwrap();
        let error = Engine::default()
            .run_tran(&deck, 20e-9, 1e-9)
            .unwrap_err()
            .to_string()
            .to_uppercase();
        assert!(error.contains("C1") && error.contains(name), "{error}");
    }
}

fn run(deck: &str, dialect: SpiceDialect, tstop: f64, tstep: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
        .run_tran(&netlist, tstop, tstep)
        .unwrap_or_else(|error| panic!("{dialect:?}: the transient runs: {error}"))
}

fn node(result: &TransientResult, name: &str) -> usize {
    result
        .node_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name}"))
}

fn branch(result: &TransientResult, name: &str) -> usize {
    result
        .branch_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("branch {name}"))
}

/// The textbook tank: the inductor starts at 1 mA and the capacitor at 0 V,
/// so i(t) = I0·cos ωt and v(t) = -I0·√(L/C)·sin ωt. The trapezoidal rule
/// keeps a lossless tank's amplitude and lags its phase by ωh - 2·atan(ωh/2)
/// a step, so after the accepted steps h_k the state is off the closed form by
/// at most its amplitude times their summed lag, plus ωh₁ for a first step
/// that starts from no capacitor current. LTspice starts this tank at
/// -1000 V: its initial-condition solve gives the inductor the conductance of
/// a 1 ps companion, L/1ps = 1 MΩ, beside its 1 mA.
#[test]
fn an_lc_tank_with_only_an_inductor_ic_rings_from_zero_volts() {
    let deck = "\
* LC tank
l1 n1 0 1u ic=1m
c1 n1 0 1n
.tran 1n 2u
.end
";
    let (inductance, capacitance) = (1e-6_f64, 1e-9_f64);
    let omega = 1.0 / (inductance * capacitance).sqrt();
    let amplitude = I0 * (inductance / capacitance).sqrt();
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Xyce] {
        let result = run(deck, dialect, 2e-6, 1e-9);
        let v = &result.voltages[node(&result, "n1")];
        let i = &result.branch_currents[branch(&result, "l1")];
        assert_eq!(result.time[0], 0.0);
        let first = result.time[1] - result.time[0];
        let mut lag = omega * first;
        for n in 1..result.time.len() {
            let step = result.time[n] - result.time[n - 1];
            lag += omega * step - 2.0 * (omega * step / 2.0).atan();
            let t = result.time[n];
            let v_bound = amplitude * lag + 1e-12 * amplitude;
            let i_bound = I0 * lag + 1e-12 * I0;
            assert!(
                (v[n] + amplitude * (omega * t).sin()).abs() <= v_bound,
                "{dialect:?} v at {t:e}: {} against {}, beyond {v_bound:e}",
                v[n],
                -amplitude * (omega * t).sin()
            );
            assert!(
                (i[n] - I0 * (omega * t).cos()).abs() <= i_bound,
                "{dialect:?} i at {t:e}: {} against {}, beyond {i_bound:e}",
                i[n],
                I0 * (omega * t).cos()
            );
        }
        // The hold is a 1e10 S clamp, which the winding's 1 mA offsets by
        // 0.1 pV.
        assert!(
            v[0].abs() <= I0 / 1e10 * (1.0 + 1e-9),
            "{dialect:?}: v(0) = {}",
            v[0]
        );
        assert!(
            (i[0] - I0).abs() <= 1e-12 * I0,
            "{dialect:?}: i(0) = {}",
            i[0]
        );
    }
}

/// An RLC ladder of `sections` with 1 mA on every inductor and no IC on any
/// capacitor: vin, then 0.5 Ω, 10 nH and 4 pF a section, into 50 Ω.
fn inductor_ic_ladder(sections: usize) -> String {
    let mut deck =
        String::from("* RLC ladder, inductor ICs only\nvin n0 0 pulse(0 1 0 1n 1n 50n 100n)\n");
    for k in 1..=sections {
        deck.push_str(&format!(
            "r{k} n{} m{k} 0.5\nl{k} m{k} n{k} 10n ic=1m\nc{k} n{k} 0 4p\n",
            k - 1
        ));
    }
    deck.push_str(&format!("rload n{sections} 0 50\n.end\n"));
    deck
}

/// Every inner node of the ladder sits between two inductors and its
/// capacitor, so nothing but the capacitor sets it at the initial-condition
/// solve: each starts at 0 V, each section's resistor carries the inductors'
/// 1 mA, and the last node's load sets it to 50 mV. One notice names every
/// capacitor held and the nodes they set.
#[test]
fn an_inductor_ic_ladder_starts_its_unset_nodes_at_zero_and_says_so_once() {
    let sections = 5;
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    let result = run(
        &inductor_ic_ladder(sections),
        SpiceDialect::BestAvailable,
        20e-9,
        0.1e-9,
    );
    let at_start = |name: &str| result.voltages[node(&result, name)][0];
    // Each hold is a 1e10 S clamp, which the 1 mA through its node offsets
    // by 0.1 pV, and each resistor's 0.5 mV drop follows from it.
    let held = I0 / 1e10 * (1.0 + 1e-9);
    for k in 1..sections {
        let n = at_start(&format!("n{k}"));
        assert!(n.abs() <= held, "n{k}: {n}");
    }
    for k in 1..=sections {
        let m = at_start(&format!("m{k}"));
        assert!((m + 0.5e-3).abs() <= held + 1e-15, "m{k}: {m}");
    }
    let last = at_start(&format!("n{sections}"));
    assert!((last - 50e-3).abs() <= 1e-15, "n{sections}: {last}");
    let notices: Vec<_> = collector
        .take()
        .into_iter()
        .filter_map(|recorded| match recorded.notice {
            EngineNotice::HeldCapacitors {
                capacitors,
                nodes,
                initial_voltages,
            } => Some((
                capacitors
                    .iter()
                    .map(|name| name.to_ascii_uppercase())
                    .collect::<Vec<_>>(),
                nodes
                    .iter()
                    .map(|name| name.to_ascii_uppercase())
                    .collect::<Vec<_>>(),
                initial_voltages,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices,
        vec![(
            (1..sections).map(|k| format!("C{k}")).collect::<Vec<_>>(),
            (1..sections).map(|k| format!("N{k}")).collect::<Vec<_>>(),
            false
        )],
        "{notices:#?}"
    );
}

/// LTspice 26.1.1 starts the 100-section ladder elsewhere: V(n1) =
/// 0.4999500049995 mV, V(n50) = 24.997500249975 mV and V(n100) =
/// 49.99500049995 mV, where RSpice starts n1 and n50 at 0 V and n100 at
/// 50 mV. The difference is LTspice's 1 ps companion: its initial-condition
/// solve gives each inductor L/1ps = 10 kΩ beside its 1 mA. Given that
/// element, RSpice's operating point is LTspice's.
#[test]
fn ltspice_starts_the_inductor_ic_ladder_from_its_one_picosecond_companion() {
    let sections = 100;
    let mut deck = String::from("* the ladder at LTspice's initial-condition solve\nvin n0 0 0\n");
    for k in 1..=sections {
        deck.push_str(&format!(
            "r{k} n{} m{k} 0.5\nrl{k} m{k} n{k} 10k\nil{k} m{k} n{k} 1m\n",
            k - 1
        ));
    }
    deck.push_str(&format!("rload n{sections} 0 50\n.op\n.end\n"));
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let op = Engine::default()
        .run_dc_op_with_abort(&netlist, &rspice_core::NoAbort)
        .expect("the companion ladder solves");
    let voltage = |name: &str| {
        op.try_voltage_named(name)
            .unwrap_or_else(|| panic!("node {name}"))
    };
    for (name, ltspice) in [
        ("n1", 0.4999500049995e-3),
        ("n50", 24.997500249975e-3),
        ("n100", 49.99500049995e-3),
    ] {
        let got = voltage(name);
        // The ladder's conductance matrix, 2 S sections against 0.1 mS
        // companions, has condition number 8.1e7, so a backward-stable solve
        // holds each voltage to 8.1e7·ε of itself.
        let bound = 8.1e7 * f64::EPSILON * ltspice;
        assert!(
            (got - ltspice).abs() <= bound,
            "{name}: {got} against LTspice's {ltspice}, beyond {bound:e}"
        );
    }
}

/// A node only windings held at their initial currents reach, with no
/// capacitor either, floats: the refusal names it.
#[test]
fn a_node_only_held_windings_reach_is_refused_by_name() {
    let deck = "\
* floating between two windings
r1 a 0 1k
l1 a mid 1u ic=1m
l2 mid 0 1u ic=1m
.tran 1n 10n
.end
";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let error = Engine::default()
        .run_tran(&netlist, 10e-9, 1e-9)
        .expect_err("nothing sets mid");
    let message = error.to_string();
    assert!(message.to_uppercase().contains("L1") && message.to_uppercase().contains("L2"));
    assert!(
        message
            .to_ascii_lowercase()
            .contains("nothing sets the voltage of node mid at the initial-condition solve"),
        "{message}"
    );
}

#[test]
fn shared_core_startup_tracks_ampere_turns_when_a_winding_ic_is_released() {
    // At t=0 the constrained bias is (50, 0) mA. With two 1 kOhm
    // terminations, 2:1 turns and initially zero drive, the right limit
    // is (40, 20) mA. Both states give 10 ampere-turns. The redistribution
    // is instantaneous, while the decay of the common field takes time.
    let deck = "* Shared Core with unequal winding ICs
VS 1 0 SIN(0 169.7 60)
R1 1 2 1k
R2 3 0 1k
L1 2 0 200 IC=0.05
L2 3 0 100
K1 L1 L2 1 cm
.model cm CORE
.tran 100u 25m
.end";
    let result = run(deck, SpiceDialect::Xyce, 25e-3, 100e-6);
    assert_eq!(result.time.last(), Some(&25e-3));
    let i1 = &result.branch_currents[branch(&result, "L1")];
    let i2 = &result.branch_currents[branch(&result, "L2")];
    assert!((i1[0] - 0.05).abs() < 1e-9 && i2[0].abs() < 1e-9);
    let field = 200. * i1[1] + 100. * i2[1];
    assert!(
        (field - 10.).abs() < 0.32,
        "first accepted state {field} At"
    );
    let v2 = &result.voltages[node(&result, "2")];
    let v3 = &result.voltages[node(&result, "3")];
    for (k, &time) in result.time.iter().enumerate().skip(1) {
        let vs = 169.7 * (std::f64::consts::TAU * 60. * time).sin();
        assert!((v2[k] - 2. * v3[k]).abs() < 1e-8, "turns at {time}");
        assert!(
            (i1[k] - (vs - v2[k]) / 1e3).abs() < 1e-10,
            "primary at {time}"
        );
        assert!((i2[k] + v3[k] / 1e3).abs() < 1e-10, "secondary at {time}");
    }

    // An unrelated 1 ns RL decay must still limit the first step. This
    // also gives a close view of the two winding currents at t = 0+.
    let mixed = deck.replace(".end", "L3 x 0 1u IC=1m\nR3 x 0 1k\n.end");
    let fast = run(&mixed, SpiceDialect::Xyce, 25e-3, 100e-6);
    let t = fast.time[1];
    let current = |name| fast.branch_currents[branch(&fast, name)][1];
    assert!(t < 1e-9, "first step {t}");
    assert!((current("L3") - 1e-3 * (-t / 1e-9).exp()).abs() < 1e-6);
    assert!((current("L1") - 0.04).abs() < 1e-6);
    assert!((current("L2") - 0.02).abs() < 1e-6);
}
