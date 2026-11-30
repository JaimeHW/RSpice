//! A DC sweep of a model card's parameter (`.DC NM:VTO 0.5 1.1 0.2`): every
//! instance bound to the model moves together, and a parameter the card does
//! not state is refused before any point solves.
//!
//! Oracle: QSPICE, one operating point per swept value, with the model card
//! reading the value from a design parameter (`.param vt=0.5` and
//! `VTO={vt}`; `.param nn=1.0` and `N={nn}`), `QSPICE64.exe mos_0.5.cir
//! -ascii` and so on for each value.

use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

const MOSFETS: &str = "\
* two NMOS instances bound to one model
VDD vdd 0 3
VG g 0 1.5
RD1 vdd d1 10k
M1 d1 g 0 0 NM W=10u L=1u
RD2 vdd d2 20k
M2 d2 g 0 0 NM W=20u L=1u
.model NM NMOS(LEVEL=1 VTO=0.7 KP=100u LAMBDA=0.02)
.end
";

const DIODES: &str = "\
* two diodes bound to one model
V1 in 0 5
R1 in a 1k
D1 a 0 DM
R2 in b 2k
D2 b 0 DM
.model DM D(IS=1e-14 N=1.2 RS=10)
.end
";

/// QSPICE's V(d1) and V(d2) at VTO = 0.5, 0.7, 0.9 and 1.1 V.
const QSPICE_MOSFETS: [(f64, f64, f64); 4] = [
    (0.5, 0.3168149108900646, 0.07587065180997163),
    (0.7, 0.4369226165001792, 0.0963682139037942),
    (0.9, 1.158301135909574, 0.134074120516012),
    (1.1, 2.165354287854178, 0.2480697851201787),
];

/// QSPICE's V(a) and V(b) at N = 1.0, 1.2, 1.4 and 1.6.
const QSPICE_DIODES: [(f64, f64, f64); 4] = [
    (1.0, 0.7352792119362269, 0.6964559168657183),
    (1.2, 0.8714369392606094, 0.8297999215138171),
    (1.4, 1.007226581069189, 0.9627862429609814),
    (1.6, 1.142630325998381, 1.095398171771987),
];

fn sweep_matches(deck: &str, swept: &str, step: f64, nodes: [&str; 2], oracle: &[(f64, f64, f64)]) {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let start = oracle[0].0;
    let stop = oracle[oracle.len() - 1].0;
    let points = Engine::new(SimulationConfig::default())
        .run_dc_sweep(&netlist, swept, start, stop, step)
        .expect("the model parameter sweeps");
    assert_eq!(points.len(), oracle.len(), "{swept}");
    for ((value, result), &(want_value, first, second)) in points.iter().zip(oracle) {
        assert!(
            (value - want_value).abs() < 1e-12,
            "{swept}: {value} != {want_value}"
        );
        for (node, want) in nodes.into_iter().zip([first, second]) {
            let got = result
                .try_voltage_named(node)
                .unwrap_or_else(|| panic!("V({node}) is solved"));
            assert!(
                (got - want).abs() <= 1e-6 * want.abs().max(1e-3),
                "{swept} = {value}: V({node}) {got}, QSPICE {want}"
            );
        }
    }
}

#[test]
fn a_mosfet_model_threshold_moves_both_instances_as_qspice_does() {
    sweep_matches(MOSFETS, "NM:VTO", 0.2, ["d1", "d2"], &QSPICE_MOSFETS);
}

#[test]
fn a_diode_model_emission_coefficient_moves_both_instances_as_qspice_does() {
    sweep_matches(DIODES, "DM:N", 0.2, ["a", "b"], &QSPICE_DIODES);
}

#[test]
fn the_card_reads_the_model_parameter_sweep() {
    let deck = MOSFETS.replace(".end", ".dc NM:VTO 0.5 1.1 0.2\n.end");
    let netlist = Netlist::parse(&deck).expect("the card parses");
    assert!(!netlist.analyses.is_empty(), "the card is an analysis");
}

#[test]
fn a_parameter_the_card_does_not_state_is_refused_by_name_before_the_sweep() {
    let netlist = Netlist::parse(MOSFETS).expect("deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_dc_sweep(&netlist, "NM:TOX", 1e-8, 2e-8, 1e-8)
        .expect_err("a parameter the card does not state is refused");
    let message = error.to_string();
    assert!(
        message.contains("NM") && message.contains("TOX"),
        "{message}"
    );
}
