//! Differential and common-mode loop gain through a pair of probes (Spectre's
//! `cmdmprobe`), on a fully differential amplifier with a common-mode
//! feedback loop.
//!
//! Two gates. The cross-analysis one: for a symmetric circuit the
//! differential loop is the half circuit's loop with the common-mode sense
//! point grounded, and the common-mode loop is the half circuit's loop with
//! the differential pair silent, so each mode's gain must equal the one-probe
//! gain of its half circuit. The oracle one: QSPICE solved [`FDA`] under
//! Tian's two injections, driven in both halves at once. The voltage deck
//! gives the probes `AC 1` and `AC 1 180` (differential) or `AC 1 0` (common
//! mode); the current deck leaves them at zero and adds `IP 0 outp AC 1` and
//! `IN 0 outn AC 1 <phase>`. The return ratio was formed from QSPICE's
//! mode-averaged output voltages and probe currents, `(q_P + s q_N)/2`.

use num_complex::Complex64;
use rspice_core::analysis::stb::StbConfig;
use rspice_core::engine::{Engine, SimulationConfig, StbAnalysisResult};
use rspice_core::netlist::{AnalysisCommand, Netlist, StbLoopMode};

/// The amplifier: a transconductance pair into resistive loads, resistive
/// feedback to its inputs, and a common-mode loop that senses the outputs'
/// average through matched resistors and steers both loads.
const FDA: &str = "\
* fully differential amplifier with common-mode feedback
G1 outp 0 inp inn 1m
G2 outn 0 inn inp 1m
RLP outp 0 100k
CLP outp 0 1p
RLN outn 0 100k
CLN outn 0 1p
RFP fp inp 10k
RFN fn inn 10k
RINP inp 0 10k
RINN inn 0 10k
RSP fp cm 100k
RSN fn cm 100k
CSP fp cm 0.2p
CSN fn cm 0.2p
GCP outp 0 cm 0 2m
GCN outn 0 cm 0 2m
VDM_P outp fp 0
VDM_N outn fn 0
.end
";

/// The differential half: the input pair sees twice its own input, and the
/// common-mode sense point is a virtual ground, so the sense resistor and its
/// capacitor go to ground and the common-mode stage is silent.
const DIFFERENTIAL_HALF: &str = "\
* differential half circuit
G1 outp 0 inp 0 2m
RLP outp 0 100k
CLP outp 0 1p
RFP fp inp 10k
RINP inp 0 10k
RSP fp 0 100k
CSP fp 0 0.2p
VHALF outp fp 0
.end
";

/// The common-mode half: the input pair is silent, the sense point moves with
/// the output, so the sense resistor carries nothing, and the common-mode
/// stage reads the probe's far side.
const COMMON_MODE_HALF: &str = "\
* common-mode half circuit
RLP outp 0 100k
CLP outp 0 1p
RFP fp inp 10k
RINP inp 0 10k
GCP outp 0 fp 0 2m
VHALF outp fp 0
.end
";

const START: f64 = 1e3;
const STOP: f64 = 1e9;

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn run_pair(mode: StbLoopMode) -> StbAnalysisResult {
    let netlist = Netlist::parse(FDA).expect("amplifier parses");
    engine()
        .run_stb(
            &netlist,
            StbConfig::new()
                .with_sweep(START, STOP, 1)
                .with_probe("VDM_P")
                .with_probe_pair("VDM_N", mode),
        )
        .expect("the pair of probes measures the loop")
}

fn run_half(deck: &str) -> StbAnalysisResult {
    let netlist = Netlist::parse(deck).expect("half circuit parses");
    engine()
        .run_stb(
            &netlist,
            StbConfig::new()
                .with_sweep(START, STOP, 1)
                .with_probe("VHALF"),
        )
        .expect("the half circuit's probe measures its loop")
}

fn assert_gains_close(actual: &StbAnalysisResult, expected: &[(f64, Complex64)], what: &str) {
    assert_eq!(actual.frequencies.len(), expected.len(), "{what}");
    for ((&frequency, &gain), &(want_frequency, want)) in actual
        .frequencies
        .iter()
        .zip(&actual.loop_gains)
        .zip(expected)
    {
        assert!(
            (frequency - want_frequency).abs() <= 1e-9 * want_frequency,
            "{what}: frequency {frequency} != {want_frequency}"
        );
        assert!(
            (gain - want).norm() <= 1e-9 * want.norm(),
            "{what} at {frequency} Hz: {gain} != {want}"
        );
    }
}

fn gains(result: &StbAnalysisResult) -> Vec<(f64, Complex64)> {
    result
        .frequencies
        .iter()
        .copied()
        .zip(result.loop_gains.iter().copied())
        .collect()
}

#[test]
fn the_differential_loop_gain_is_the_half_circuit_loop_gain() {
    assert_gains_close(
        &run_pair(StbLoopMode::Differential),
        &gains(&run_half(DIFFERENTIAL_HALF)),
        "differential loop against its half circuit",
    );
}

#[test]
fn the_common_mode_loop_gain_is_the_common_mode_feedback_loop_gain() {
    assert_gains_close(
        &run_pair(StbLoopMode::CommonMode),
        &gains(&run_half(COMMON_MODE_HALF)),
        "common-mode loop against its half circuit",
    );
}

/// QSPICE (`QSPICE64.exe fda_dm_v.cir -ascii`, and the three other decks the
/// module names), with the return ratio formed from its solutions.
const QSPICE_DIFFERENTIAL: [(f64, f64, f64); 7] = [
    (1e3, 1.428571411997398e+01, -1.538739241060711e-03),
    (1e4, 1.428569771170399e+01, -1.538737473686680e-02),
    (1e5, 1.428405707502610e+01, -1.538560757841012e-01),
    (1e6, 1.412187482626194e+01, -1.521091824311985e+00),
    (1e7, 6.613199181157102e+00, -7.123192444885433e+00),
    (1e8, 1.220811245687392e-01, -1.314957134013017e+00),
    (1e9, 1.231227705323834e-03, -1.326176884780159e-01),
];

const QSPICE_COMMON_MODE: [(f64, f64, f64); 7] = [
    (1e3, 3.333333296779243e+01, -3.490658465709330e-03),
    (1e4, 3.333329677928332e+01, -3.490654676057556e-02),
    (1e5, 3.332967832511243e+01, -3.490275752422791e-01),
    (1e6, 3.297175755172826e+01, -3.452794376681750e+00),
    (1e7, 1.589858449722883e+01, -1.664895875299031e+01),
    (1e8, 3.012167832360781e-01, -3.154334777841350e+00),
    (1e9, 3.039358353022892e-03, -3.182808624494481e-01),
];

fn oracle(table: &[(f64, f64, f64)]) -> Vec<(f64, Complex64)> {
    table
        .iter()
        .map(|&(frequency, re, im)| (frequency, Complex64::new(re, im)))
        .collect()
}

#[test]
fn both_loops_match_qspice_under_two_injections() {
    assert_gains_close(
        &run_pair(StbLoopMode::Differential),
        &oracle(&QSPICE_DIFFERENTIAL),
        "differential loop against QSPICE",
    );
    assert_gains_close(
        &run_pair(StbLoopMode::CommonMode),
        &oracle(&QSPICE_COMMON_MODE),
        "common-mode loop against QSPICE",
    );
}

#[test]
fn the_card_names_the_second_probe_and_the_loop() {
    let card = |tail: &str| {
        FDA.replace(
            ".end",
            &format!(".stb dec 1 1k 1g probe=VDM_P {tail}\n.end"),
        )
    };
    let netlist = Netlist::parse(&card("probe2=VDM_N loop=cm")).expect("pair card parses");
    let command = netlist
        .analyses
        .iter()
        .find(|analysis| matches!(analysis, AnalysisCommand::Stb { .. }))
        .expect("the deck carries the card");
    let config = StbConfig::try_from(command).expect("the card maps to a run");
    let (second, mode) = config.probe_pair.clone().expect("a pair");
    assert!(second.eq_ignore_ascii_case("VDM_N"));
    assert_eq!(mode, StbLoopMode::CommonMode);
    assert_gains_close(
        &engine().run_stb(&netlist, config).expect("the card runs"),
        &oracle(&QSPICE_COMMON_MODE),
        "the card's common-mode loop",
    );

    let differential = Netlist::parse(&card("probe2=VDM_N")).expect("loop defaults");
    let Some(AnalysisCommand::Stb {
        pair: Some(pair), ..
    }) = differential.analyses.first()
    else {
        panic!("expected a pair card: {:?}", differential.analyses);
    };
    assert_eq!(
        pair.mode,
        StbLoopMode::Differential,
        "a pair defaults to the differential loop"
    );

    assert!(
        Netlist::parse(&card("loop=dm")).is_err(),
        "a loop with no second probe"
    );
    assert!(
        Netlist::parse(&card("probe2=VDM_N loop=xx")).is_err(),
        "an unknown loop"
    );
}

#[test]
fn a_pair_is_refused_by_name_before_the_solve() {
    let netlist = Netlist::parse(FDA).expect("amplifier parses");
    let refusal = |second: &str| {
        engine()
            .run_stb(
                &netlist,
                StbConfig::new()
                    .with_sweep(START, STOP, 1)
                    .with_probe("VDM_P")
                    .with_probe_pair(second, StbLoopMode::Differential),
            )
            .expect_err("the pair is refused")
            .to_string()
    };
    let missing = refusal("VNOWHERE");
    assert!(missing.contains("VNOWHERE"), "{missing}");
    let same = refusal("vdm_p");
    assert!(same.contains("VDM_P") && same.contains("second"), "{same}");
}
