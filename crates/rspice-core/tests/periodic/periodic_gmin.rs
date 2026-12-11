//! The deck's junction GMIN in harmonic balance and in the periodic analyses
//! built on its device laws. Every SPICE tool loads GMIN beside each junction
//! in every analysis, so a steady state at rest is the operating point that
//! reads the same GMIN, a driven steady state moves by GMIN's own size when
//! it is lifted, and `.options gmin` reaches every device family the periodic
//! solvers stamp.

use num_complex::Complex64;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::pss::PssConfig;
use rspice_core::analysis::quasi_periodic::{QuasiPeriodicGrid, QuasiPeriodicSampling};
use rspice_core::engine::{Engine, HbAnalysisResult, PssDcOperatingPointSeed, QpssConfig};
use rspice_core::{Netlist, NoAbort};

const F0: f64 = 1.0e6;

/// The operating point's and the steady state's own convergence, tight enough
/// that neither shows beside a junction GMIN of 1e-12 S.
const RELTOL: f64 = 1e-10;
const VNTOL: f64 = 1e-12;
const TIGHT: &str = ".options reltol=1e-10 vntol=1e-12 abstol=1e-15\n";

fn deck(body: &str) -> Netlist {
    Netlist::parse(&format!("{body}.end\n")).expect("deck parses")
}

fn steady_state(netlist: &Netlist, harmonics: usize) -> HbAnalysisResult {
    Engine::default()
        .run_hb(
            netlist,
            HbConfig::new(F0)
                .with_harmonics(harmonics)
                .with_tolerance(1e-11),
        )
        .expect("harmonic balance solves")
}

/// Every non-ground node's operating-point voltage, by name.
fn operating_point(netlist: &Netlist) -> Vec<(String, f64)> {
    let dc = Engine::default()
        .run_dc_op(netlist)
        .expect("the operating point solves");
    dc.node_names
        .into_iter()
        .zip(dc.node_voltages)
        .skip(1)
        .collect()
}

fn spectrum<'a>(steady: &'a HbAnalysisResult, node: &str) -> &'a [Complex64] {
    &steady
        .result
        .spectral_voltages
        .iter()
        .find(|spectrum| spectrum.node_name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} has a spectrum"))
        .coefficients
}

fn voltage(point: &[(String, f64)], node: &str) -> f64 {
    point
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} has an operating point"))
        .1
}

/// The two-stage CMOS amplifier of the loop-gain tests: an NMOS pair into a
/// PMOS mirror, a PMOS common-source second stage, unity feedback. Its first
/// stage drives a 1 MOhm node, where 1e-12 S beside each junction moves the
/// operating point by 1e-8 V and its loop gain by four parts in a million.
const CMOS_AMPLIFIER: &str = "* two-stage CMOS amplifier\n\
     vdd vdd 0 dc 3\nvin in 0 sin(1.5 {drive} 1meg)\nitail tail 0 dc 20u\n\
     m1 d1 fb tail 0 nm w=10u l=1u\nm2 n1 in tail 0 nm w=10u l=1u\n\
     m3 d1 d1 vdd vdd pm w=20u l=1u\nm4 n1 d1 vdd vdd pm w=20u l=1u\n\
     m5 out n1 vdd vdd pm w=40u l=1u\nrl out 0 20k\n\
     cc n1 out 2p\ncl out 0 1p\n\
     vprobe out fb 0\n\
     .model nm nmos level=1 vto=0.6 kp=100u lambda=0.05 cgso=1e-10 cgdo=1e-10 \
     cbd=10f cbs=10f\n\
     .model pm pmos level=1 vto=-0.6 kp=40u lambda=0.05 cgso=1e-10 cgdo=1e-10 \
     cbd=10f cbs=10f\n";

fn amplifier(drive: f64, options: &str) -> Netlist {
    deck(&format!(
        "{}{TIGHT}{options}",
        CMOS_AMPLIFIER.replace("{drive}", &drive.to_string())
    ))
}

/// At rest the steady state is time-invariant, so its DC harmonic is the
/// operating point. Both read the deck's GMIN, so they agree to the
/// tolerance both solves reach, forty times finer than the 1e-8 V that
/// 1e-12 S on one side alone would put between them.
#[test]
fn at_rest_the_steady_state_is_the_operating_point() {
    let netlist = amplifier(0.0, "");
    let steady = steady_state(&netlist, 4);
    let point = operating_point(&netlist);
    for (node, expected) in &point {
        let actual = spectrum(&steady, node)[0].re;
        assert!(
            (actual - expected).abs() <= RELTOL * expected.abs() + VNTOL,
            "{node}: harmonic balance {actual:.12} V, operating point {expected:.12} V"
        );
    }
    // The comparison is not empty: GMIN moves this operating point.
    let without = operating_point(&amplifier(0.0, ".options gmin=0\n"));
    let moved = point
        .iter()
        .map(|(node, value)| (value - voltage(&without, node)).abs())
        .fold(0.0, f64::max);
    assert!(
        moved > 1e-9,
        "GMIN moves the operating point by {moved:e} V"
    );
}

/// The largest difference between two steady states' harmonics over every
/// node they share.
fn largest_shift(actual: &HbAnalysisResult, reference: &HbAnalysisResult) -> f64 {
    actual
        .result
        .spectral_voltages
        .iter()
        .flat_map(|spectrum| {
            spectrum
                .coefficients
                .iter()
                .zip(self::spectrum(reference, &spectrum.node_name))
                .map(|(a, b)| (a - b).norm())
        })
        .fold(0.0, f64::max)
}

/// A diode clipper driven across its knee: the junction conducts through
/// half of each period and blocks through the other. GMIN carries at most
/// GMIN times the peak drive through the 1 kOhm source, so lifting it moves
/// no harmonic by more than that, and leaves the steady state's own
/// convergence the only other difference.
#[test]
fn a_driven_clipper_moves_by_gmin_and_no_more() {
    let clipper = |options: &str| {
        deck(&format!(
            "* diode clipper\nvin in 0 sin(0 1 1meg)\nrs in out 1k\nd1 out 0 dd\n\
             cl out 0 10p\n.model dd d is=1e-14 cjo=2p tt=1n\n{TIGHT}{options}"
        ))
    };
    let with = steady_state(&clipper(""), 24);
    let without = steady_state(&clipper(".options gmin=0\n"), 24);
    let shift = largest_shift(&with, &without);
    let bound = 1e-12 * 1.0 * 1e3;
    assert!(
        shift <= bound + 1e-12,
        "lifting GMIN moves a harmonic by {shift:e} V, beyond its own {bound:e} V"
    );
    // GMIN does reach the steady state: a deck GMIN of 1e-6 S moves it by
    // the same law, a million times further.
    let large = steady_state(&clipper(".options gmin=1e-6\n"), 24);
    let moved = largest_shift(&large, &without);
    assert!(
        moved > 0.2 * 1e-6 * 1e3 && moved <= 1e-6 * 1e3,
        "a deck GMIN of 1e-6 S moves a harmonic by {moved:e} V"
    );
}

/// The amplifier driven by a 100 mV tone: lifting GMIN moves its harmonics,
/// and by no more than a few times what it moves the operating point.
#[test]
fn a_driven_amplifier_moves_by_gmin_and_no_more() {
    let with = steady_state(&amplifier(0.1, ""), 8);
    let without = steady_state(&amplifier(0.1, ".options gmin=0\n"), 8);
    let at_rest = operating_point(&amplifier(0.0, ""));
    let at_rest_without = operating_point(&amplifier(0.0, ".options gmin=0\n"));
    let rest_shift = at_rest
        .iter()
        .map(|(node, value)| (value - voltage(&at_rest_without, node)).abs())
        .fold(0.0, f64::max);
    let shift = largest_shift(&with, &without);
    assert!(
        shift > 0.0 && shift <= 4.0 * rest_shift,
        "lifting GMIN moves a driven harmonic by {shift:e} V, the operating point by {rest_shift:e} V"
    );
}

/// A reverse-biased junction of each family the periodic solvers stamp, fed
/// through 1 MOhm under `.options gmin=1e-6`: the deck's GMIN is the
/// junction's whole conductance, so it halves the node, or thirds it where
/// two junctions or a channel shunt share it. A JFET's gate takes QSPICE's
/// GMIN/10 to its source, which holds the node at QSPICE's -0.9090909 V
/// (ngspice's GMIN across both junctions gives -0.3333333 V). The steady
/// state's DC harmonic is the operating point's, which reads the same GMIN.
#[test]
fn the_deck_gmin_reaches_every_family_harmonic_balance_stamps() {
    // QSPICE's operating point for the JFET deck.
    const QSPICE_JFET: f64 = -0.909_090_890_909_091;
    for (family, bias, device) in [
        ("diode", 1.0, "d1 0 a dd\n.model dd d is=1e-14\n"),
        ("bjt", 1.0, "q1 a 0 0 qn\n.model qn npn is=1e-16 bf=100\n"),
        (
            "level-1 mos",
            1.0,
            "m1 a 0 0 0 nm w=10u l=1u\n.model nm nmos level=1 vto=0.6 kp=100u\n",
        ),
        (
            "jfet",
            -1.0,
            "j1 0 a 0 jm\n.model jm njf vto=-2 beta=1e-4\n",
        ),
        (
            "bsim3",
            1.0,
            "m1 a 0 0 0 nm3 w=1u l=0.5u\n.model nm3 nmos level=49\n",
        ),
        (
            "bsim4",
            1.0,
            "m1 a 0 0 0 nm4 w=1u l=0.1u\n.model nm4 nmos level=54 version=4.8\n",
        ),
    ] {
        let netlist = deck(&format!(
            "* {family} under gmin\nvin in 0 dc {bias} sin({bias} 0.01 1meg)\nr1 in a 1meg\n\
             {device}.options gmin=1e-6\n"
        ));
        let expected = voltage(&operating_point(&netlist), "a");
        if family == "jfet" {
            assert!(
                (expected - QSPICE_JFET).abs() <= 1e-9 * QSPICE_JFET.abs(),
                "{family}: the operating point reads the deck GMIN, {expected} V, QSPICE {QSPICE_JFET} V"
            );
        } else {
            assert!(
                (expected / bias) < 0.6,
                "{family}: the operating point reads the deck GMIN, {expected} V of {bias} V"
            );
        }
        let actual = spectrum(&steady_state(&netlist, 4), "a")[0].re;
        assert!(
            (actual - expected).abs() <= 1e-6 * expected.abs(),
            "{family}: harmonic balance {actual} V, operating point {expected} V"
        );
    }
}

/// The reverse diode under `.options gmin=1e-6`, with an AC stimulus.
fn reverse_diode() -> Netlist {
    deck(
        "* reverse diode under gmin\nvin in 0 dc 1 ac 1 sin(1 0.01 1meg)\nr1 in a 1meg\n\
         d1 0 a dd\nca a 0 1p\n.model dd d is=1e-14\n.options gmin=1e-6\n",
    )
}

/// The periodic small-signal solves read the steady state's linearization,
/// whose conductance spectrum carries the deck's GMIN: at rest, periodic AC
/// is the stationary AC response, set by GMIN beside the junction.
#[test]
fn periodic_ac_at_rest_reads_the_gmin_stationary_ac_reads() {
    let netlist = reverse_diode();
    let engine = Engine::default();
    let offset = 1.3e5;
    let ac = engine.run_ac(&netlist, &[offset]).expect("AC solves");
    let node = ac[0]
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("a"))
        .expect("node a");
    let expected = ac[0].voltages[node];
    let steady = engine
        .run_hb(
            &netlist,
            HbConfig::new(F0).with_harmonics(4).with_tolerance(1e-11),
        )
        .expect("harmonic balance solves");
    let response = engine
        .run_pac_from_hb_with_abort(
            &netlist,
            PacConfig::new()
                .with_fundamental(F0)
                .with_sweep(offset, offset, 1)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(0, 0)
                .with_input_source("vin")
                .with_output_node("a")
                .with_tolerances(1e-10, 1e-15),
            &steady.operating_point,
            &NoAbort,
        )
        .expect("periodic AC solves");
    let actual = response
        .result
        .conversion_matrix
        .get(0, 0, 0)
        .expect("sideband 0");
    assert!(
        expected.norm() < 0.6,
        "GMIN sets the stationary response: {expected}"
    );
    assert!(
        (actual - expected).norm() <= 1e-6 * expected.norm(),
        "periodic AC {actual}, stationary AC {expected}"
    );
}

/// A JFET gate held at -0.909 V through 1 MOhm by QSPICE's gate GMIN under
/// `.options gmin=1e-6`. QSPICE loads that GMIN/10 in DC and transient but
/// not in AC: its AC response at 130 kHz is the bare RC divider,
/// 0.599813365367 - 0.489936008162j V. Periodic AC about a steady state at
/// rest is that AC response, so its linearization loads what AC loads.
#[test]
fn periodic_ac_at_rest_loads_the_jfet_gate_as_stationary_ac_does() {
    const QSPICE_AC: Complex64 = Complex64::new(0.599_813_365_367_177, -0.489_936_008_161_758_6);
    let netlist = deck(
        "* jfet gate under gmin\nvin in 0 dc -1 ac 1 sin(-1 0.01 1meg)\nr1 in a 1meg\n\
         j1 0 a 0 jm\nca a 0 1p\n.model jm njf vto=-2 beta=1e-4\n.options gmin=1e-6\n",
    );
    let engine = Engine::default();
    let offset = 1.3e5;
    let ac = engine.run_ac(&netlist, &[offset]).expect("AC solves");
    let node = ac[0]
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("a"))
        .expect("node a");
    let expected = ac[0].voltages[node];
    assert!(
        (expected - QSPICE_AC).norm() <= 1e-9 * QSPICE_AC.norm(),
        "stationary AC {expected}, QSPICE {QSPICE_AC}"
    );
    let steady = engine
        .run_hb(
            &netlist,
            HbConfig::new(F0).with_harmonics(4).with_tolerance(1e-11),
        )
        .expect("harmonic balance solves");
    let response = engine
        .run_pac_from_hb_with_abort(
            &netlist,
            PacConfig::new()
                .with_fundamental(F0)
                .with_sweep(offset, offset, 1)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(0, 0)
                .with_input_source("vin")
                .with_output_node("a")
                .with_tolerances(1e-10, 1e-15),
            &steady.operating_point,
            &NoAbort,
        )
        .expect("periodic AC solves");
    let actual = response
        .result
        .conversion_matrix
        .get(0, 0, 0)
        .expect("sideband 0");
    assert!(
        (actual - expected).norm() <= 1e-6 * expected.norm(),
        "periodic AC {actual}, stationary AC {expected}"
    );
}

/// The quasi-periodic solve stamps the same device laws: its DC lattice
/// point is the operating point under the deck's GMIN.
#[test]
fn the_quasi_periodic_steady_state_reads_the_deck_gmin() {
    let netlist = reverse_diode();
    let expected = voltage(&operating_point(&netlist), "a");
    let mut config = QpssConfig::new(vec![F0, F0 * std::f64::consts::SQRT_2], vec![2, 2]);
    config.grid.sampling = QuasiPeriodicSampling::Exact(vec![8, 8]);
    config.solver.relative_tolerance = 1e-10;
    let grid =
        QuasiPeriodicGrid::new_with_abort(config.grid.clone(), &Default::default(), &NoAbort)
            .expect("grid");
    let point = Engine::default()
        .run_qpss(&netlist, config)
        .expect("QPSS solves");
    let row = point
        .node_names()
        .iter()
        .position(|name| name.eq_ignore_ascii_case("a"))
        .expect("node a");
    let actual = point.spectra()[row][grid.index_of(&[0, 0]).expect("DC lattice point")].re;
    assert!(
        (actual - expected).abs() <= 1e-6 * expected.abs(),
        "QPSS {actual} V, operating point {expected} V"
    );
}

/// Shooting integrates the transient's device laws, which read the deck's
/// GMIN whether the orbit starts from its own operating point or from one the
/// caller binds, which runs no DC solve: either way the orbit's mean is the
/// operating point's. The orbit carries its own discretisation, a few parts
/// in a million here; without the deck's GMIN the node would sit at 1 V.
#[test]
fn the_shooting_steady_state_reads_the_deck_gmin() {
    let netlist = reverse_diode();
    let expected = voltage(&operating_point(&netlist), "a");
    let engine = Engine::default();
    let dc = engine
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    let seed = PssDcOperatingPointSeed::try_new(
        dc.node_names.into_iter().skip(1).collect(),
        dc.branch_names,
        dc.node_voltages
            .iter()
            .skip(1)
            .chain(&dc.branch_currents)
            .copied()
            .collect(),
    )
    .expect("the operating point seeds the orbit");
    let config = || {
        PssConfig::new(F0)
            .with_points_per_period(64)
            .with_tstab_periods(0)
    };
    for (start, pss) in [
        (
            "its own operating point",
            engine.run_pss(&netlist, config()),
        ),
        (
            "a bound operating point",
            engine.run_pss_with_dc_seed_and_abort(&netlist, config(), &seed, &NoAbort),
        ),
    ] {
        let pss = pss.expect("shooting solves");
        let node = pss
            .result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("a"))
            .expect("node a");
        // The orbit's mean over one period, by the trapezoidal rule.
        let time = &pss.result.time;
        let samples = &pss.result.waveforms[node].values;
        let area = time
            .windows(2)
            .zip(samples.windows(2))
            .map(|(t, v)| 0.5 * (t[1] - t[0]) * (v[0] + v[1]))
            .sum::<f64>();
        let mean = area / (time[time.len() - 1] - time[0]);
        assert!(
            (mean - expected).abs() <= 1e-4 * expected.abs(),
            "shooting from {start}: mean {mean} V, operating point {expected} V"
        );
    }
}
