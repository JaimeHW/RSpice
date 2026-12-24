//! A bench that feeds several transistors from one supply, each through its
//! own 0 V ammeter.
//!
//! The supply node's equation holds the branch currents alone, amperes. Each
//! of them is solved from a row that holds the supply voltage across a drain
//! resistance of milliohms, kiloamperes, and keeps a rounding of that row: a
//! picoampere or two, which is what the operating point's residual test
//! allows the supply node. The solve is refined when that test refuses it.

use rspice_core::SimulationResult;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

/// The 2N7002 card's static part: 2.2 mohm of RD at -55 C.
const SMALL_SIGNAL: &str = ".model PM VDMOS(VTO=2.444 KP=0.4804 RS=0.9709 RD=0.006765 \
                            KSUBTHRES=0.1946 IS=2.071e-12 N=1.181 TRS1=0.0083 TRD1=0.0083 \
                            VTOTC=-0.00185)";
/// A 40 V power MOSFET of about a milliohm.
const MILLIOHM: &str = ".model PM VDMOS(VTO=3 KP=200 RS=0.0008 RD=0.001 IS=1e-11 N=1.1 \
                        TRS1=0.004 TRD1=0.006 VTOTC=-0.005)";
/// RD of the two cards at -55 C, `RD (1 - 82 TRD1)`.
const SMALL_SIGNAL_RD: f64 = 0.006765 * (1.0 - 82.0 * 0.0083);
const MILLIOHM_RD: f64 = 0.001 * (1.0 - 82.0 * 0.006);
const OUTPUT_CURVE_GATES: [f64; 7] = [0.0, 1.5, 2.0, 2.5, 3.0, 5.0, 10.0];

fn milliohm_gates() -> Vec<f64> {
    (0..10).map(|i| 3.5 + 0.15 * f64::from(i) / 9.0).collect()
}

/// One transistor per gate voltage of `gates` on the supply `v`, each behind
/// its own ammeter `VS<i>`, at -55 C.
fn bench(card: &str, gates: &[f64], supply: &str, analysis: &str) -> String {
    let mut deck = format!("supply rail\n{card}\n");
    for (i, gate) in gates.iter().enumerate() {
        deck += &format!("M{i} d{i} g{i} 0 PM\nVS{i} v d{i} 0\nVG{i} g{i} 0 {gate}\n");
    }
    deck + &format!("VD v 0 {supply}\n{analysis}\n.options temp=-55\n.end\n")
}

fn branch(point: &SimulationResult, name: &str) -> f64 {
    let index = point
        .branch_names
        .iter()
        .position(|branch| branch.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("no branch {name} in {:?}", point.branch_names));
    point.branch_currents[index]
}

fn sweep(deck: &str, stop: f64, step: f64) -> Vec<(f64, SimulationResult)> {
    let netlist = Netlist::parse(deck).expect("deck parses");
    Engine::new(SimulationConfig::default())
        .run_dc_sweep(&netlist, "VD", 0.0, stop, step)
        .unwrap_or_else(|error| panic!("sweep to {stop} V by {step} V: {error}"))
}

/// What a drain current is known to at `supply`: ABSTOL, and the eight ulps
/// of the supply voltage across RD the engine allows a solve
/// (`SOLVE_ROUNDING`). At 40 V across half a milliohm that is 1.4e-10 A.
fn resolved_current(supply: f64, rd: f64) -> f64 {
    let abstol = SimulationConfig::default()
        .convergence_config
        .current_abstol;
    abstol + 8.0 * f64::EPSILON * supply / rd
}

/// Each ammeter of the bench reads what its transistor draws from a supply
/// of its own, and the supply gives their sum: the bench adds nothing but
/// 0 V sources. A lone transistor has always solved.
fn assert_bench_matches_lone_transistors(card: &str, rd: f64, gates: &[f64], stop: f64) {
    let points = sweep(&bench(card, gates, "0", ".dc VD 0 1 1"), stop, 1.0);
    assert_eq!(points.len(), stop as usize + 1);
    for (i, &gate) in gates.iter().enumerate() {
        let lone = format!(
            "lone\n{card}\nM0 d g 0 PM\nVG g 0 {gate}\nVD d 0 0\n.options temp=-55\n.end\n"
        );
        for ((supply, together), (_, alone)) in points.iter().zip(sweep(&lone, stop, 1.0)) {
            let (metered, drawn) = (branch(together, &format!("VS{i}")), -branch(&alone, "VD"));
            assert!(
                (metered - drawn).abs() <= resolved_current(*supply, rd),
                "VS{i} at {supply} V: {metered:e} on the bench, {drawn:e} alone"
            );
        }
    }
    for (supply, point) in &points {
        let drawn: f64 = (0..gates.len())
            .map(|i| branch(point, &format!("VS{i}")))
            .sum();
        let given = -branch(point, "VD");
        assert!(
            (given - drawn).abs() <= resolved_current(*supply, rd),
            "at {supply} V the supply gives {given:e} and the ammeters read {drawn:e}"
        );
    }
}

/// Every operating point from 14 V up could stop the sweep: Newton stood on
/// the answer, 2e-12 A of rounding from the supply node's balance.
#[test]
fn seven_metered_transistors_on_one_supply_sweep_to_sixty_volts() {
    assert_bench_matches_lone_transistors(SMALL_SIGNAL, SMALL_SIGNAL_RD, &OUTPUT_CURVE_GATES, 60.0);
}

#[test]
fn ten_metered_milliohm_transistors_on_one_supply_sweep_to_forty_volts() {
    assert_bench_matches_lone_transistors(MILLIOHM, MILLIOHM_RD, &milliohm_gates(), 40.0);
}

/// A sweep in twentieth-volt steps, which starts each point from a nearer
/// one, lands on the same supply current, the sum of ten drain currents.
#[test]
fn a_finer_sweep_of_the_bench_finds_the_same_currents() {
    let deck = bench(MILLIOHM, &milliohm_gates(), "0", ".dc VD 0 1 1");
    let coarse = sweep(&deck, 40.0, 1.0);
    let fine = sweep(&deck, 40.0, 0.05);
    for (supply, point) in &coarse {
        let (_, near) = fine
            .iter()
            .find(|(value, _)| (value - supply).abs() < 1e-6)
            .expect("the fine sweep passes every volt");
        let (coarse, fine) = (branch(point, "VD"), branch(near, "VD"));
        assert!(
            (coarse - fine).abs() <= 10.0 * resolved_current(*supply, MILLIOHM_RD),
            "at {supply} V: {coarse:e} in 1 V steps, {fine:e} in 0.05 V steps"
        );
    }
}

/// The transient asks the supply node for the same balance, at t = 0 and at
/// every step. It refused steps that had solved, and cut them.
#[test]
fn a_transient_of_the_bench_starts_and_cuts_no_step_on_the_supply_balance() {
    let engine = Engine::new(SimulationConfig::default());
    let held = bench(SMALL_SIGNAL, &OUTPUT_CURVE_GATES, "30", ".tran 1u 2u");
    engine
        .run_tran(&Netlist::parse(&held).expect("deck parses"), 2e-6, 1e-6)
        .expect("the bench starts at 30 V");

    let ramp = bench(
        SMALL_SIGNAL,
        &OUTPUT_CURVE_GATES,
        "PWL(0 0 100u 60)",
        ".tran 0.1u 100u 0 0.1u",
    );
    let waveform = engine
        .run_tran(&Netlist::parse(&ramp).expect("deck parses"), 1e-4, 1e-7)
        .expect("the bench ramps to 60 V");
    assert!(waveform.time.len() > 900, "{} points", waveform.time.len());
    let quality = engine.convergence_quality();
    assert_eq!(quality.timestep_reductions, quality.lte_rejections);
}

/// A node whose equation has no solution stays refused beside the same bench:
/// 1 kohm never draws the `1 mA + V^2 / 1 kohm` a source feeds it. Refining a
/// solve cannot close a residual the equations leave.
#[test]
fn a_bench_beside_an_equation_without_a_solution_is_refused() {
    let deck = bench(SMALL_SIGNAL, &OUTPUT_CURVE_GATES, "30", ".op").replace(
        ".options",
        "R1 x 0 1k\nB1 0 x I={1m + V(x)*V(x)/1k}\n.options",
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let refused = Engine::new(SimulationConfig::default()).run_dc_op(&netlist);
    assert!(refused.is_err(), "v = 1 + v^2 has no real solution");
}

/// Saturated 2N3904 switches, each with two blocked diodes in series from
/// ground to its base. The node between the diodes is held by some 1e-11 S.
/// What the siemens around it round away moves that node by microvolts from
/// one iterate to the next, and the test of a transistor whose base
/// resistance falls with its current allows one. Whether every node passes is
/// luck: six switches and eight stopped the direct Newton and every aid. The
/// exact sums of the stamps are no aid of continuation, so they answer with
/// every aid off as well.
#[test]
fn nodes_between_two_blocked_diodes_do_not_stop_the_operating_point() {
    const CARDS: &str = ".model D916 D(IS=4n N=1.9 RS=0.6)\n\
        .model M0 NPN(IS=4.56e-15 BF=223.2 VAF=102.3 IKF=0.2417 NK=0.5362 ISE=1.071e-15 \
        NE=1.354 BR=4.425 ISC=1.206e-10 NC=1.989 IKR=0.001 RB=89.59 RBM=1.452 \
        IRB=2.015e-05 RE=0.05512 RC=0.2225)\n";
    for switches in 1..=8 {
        let mut deck = format!("blocked diodes\n{CARDS}");
        for i in 1..=switches {
            let (collector, base) = (27.5 * f64::from(i), 1e3 * f64::from(i));
            deck += &format!(
                "VC{i} v{i} 0 3\nRC{i} v{i} c{i} {collector}\nVI{i} i{i} 0 10.9\n\
                 RB{i} i{i} b{i} {base}\nQ{i} c{i} b{i} 0 M0\n\
                 DA{i} 0 m{i} D916\nDB{i} m{i} b{i} D916\n"
            );
        }
        let netlist = Netlist::parse(&(deck + ".op\n.end\n")).expect("the bench parses");
        for aids in [true, false] {
            let mut config = SimulationConfig::default();
            config.convergence_config.source_stepping &= aids;
            config.convergence_config.pseudo_transient &= aids;
            config.convergence_config.gmin_stepping &= aids;
            config.convergence_config.arc_length &= aids;
            let point = Engine::new(config)
                .run_dc_op(&netlist)
                .unwrap_or_else(|error| panic!("{switches} switches, aids {aids}: {error}"));
            for i in 1..=switches {
                let node = |name: &str| point.try_voltage_named(&format!("{name}{i}")).unwrap();
                // The same current through two equal diodes.
                let (middle, base) = (node("m"), node("b"));
                assert!(
                    (middle - 0.5 * base).abs() <= 1e-3 * middle + 1e-6,
                    "switch {i} of {switches}: {middle} V between the diodes, {base} V at the base"
                );
                assert!(node("c") < 0.2, "switch {i} of {switches} is saturated");
            }
        }
    }
}
