//! A DC sweep of a model card's parameter (`.DC NM:VTO 0.5 1.1 0.2`): every
//! instance bound to the model moves together. A parameter the card leaves
//! out is swept from its default, and a name the model does not have is
//! refused before any point solves.
//!
//! Oracle: QSPICE, one operating point per swept value, with the model card
//! reading the value from a design parameter (`.param vt=0.5` and
//! `VTO={vt}`; `.param nn=1.0` and `N={nn}`), `QSPICE64.exe mos_0.5.cir
//! -ascii` and so on for each value. For a parameter the card leaves out,
//! QSPICE's card states it the same way (`GAMMA={gam}`, `RS={rs}`), and
//! its bare card gives the same voltages as the sweep's first point, at the
//! default.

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

/// Two NMOS instances whose sources stand above their grounded bulk, on a
/// card that leaves GAMMA at its default of 0.
const MOSFETS_AT_DEFAULT_GAMMA: &str = "\
* two NMOS instances, the card silent on the body effect
VDD vdd 0 3
VG g 0 1.5
RD1 vdd d1 5k
M1 d1 g s1 0 NG W=10u L=1u
RS1 s1 0 1k
RD2 vdd d2 5k
M2 d2 g s2 0 NG W=20u L=1u
RS2 s2 0 1k
.model NG NMOS(LEVEL=1 VTO=0.7 KP=100u)
.end
";

/// Two diodes on a card that leaves RS at its default of 0.
const DIODES_AT_DEFAULT_RS: &str = "\
* two diodes, the card silent on ohmic resistance
V1 in 0 5
R1 in a 1k
D1 a 0 DR
R2 in b 2k
D2 b 0 DR
.model DR D(IS=1e-14 N=1.2)
.end
";

/// QSPICE's V(d1) and V(d2) at GAMMA = 0, 0.2, 0.4 and 0.6 V^0.5.
const QSPICE_GAMMA: [(f64, f64, f64); 4] = [
    (0.0, 2.062257731742501, 1.623475370843135),
    (0.2, 2.103084609720524, 1.701089190228535),
    (0.4, 2.140222619801748, 1.770130821450984),
    (0.6, 2.174163113341575, 1.831945023311849),
];

/// QSPICE's V(a) and V(b) at RS = 0, 10, 20 and 30 ohm.
const QSPICE_RS: [(f64, f64, f64); 4] = [
    (0.0, 0.8304578642321235, 0.8091025859634617),
    (10.0, 0.8714369392606094, 0.8297999215138171),
    (20.0, 0.9116154639327051, 0.8502930879664105),
    (30.0, 0.9510166980361677, 0.8705850951784865),
];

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
fn a_mosfet_parameter_the_card_leaves_at_its_default_sweeps_as_qspice_does() {
    sweep_matches(
        MOSFETS_AT_DEFAULT_GAMMA,
        "NG:GAMMA",
        0.2,
        ["d1", "d2"],
        &QSPICE_GAMMA,
    );
}

#[test]
fn a_diode_parameter_the_card_leaves_at_its_default_sweeps_as_qspice_does() {
    sweep_matches(DIODES_AT_DEFAULT_RS, "DR:RS", 10.0, ["a", "b"], &QSPICE_RS);
}

#[test]
fn a_parameter_the_model_does_not_have_is_refused_by_name_before_the_sweep() {
    let netlist = Netlist::parse(MOSFETS).expect("deck parses");
    for parameter in ["VTOO", "TOX"] {
        let error = Engine::new(SimulationConfig::default())
            .run_dc_sweep(&netlist, &format!("NM:{parameter}"), 1e-8, 2e-8, 1e-8)
            .expect_err("a parameter the model does not have is refused");
        let message = error.to_string();
        assert!(
            message.contains("Model NM has no parameter") && message.contains(parameter),
            "{message}"
        );
    }
}
