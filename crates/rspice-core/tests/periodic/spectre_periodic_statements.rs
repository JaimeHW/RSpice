//! A Spectre deck's periodic statements run as the cards they lower to.
//!
//! Each small-signal analysis binds to the steady state before it, and around
//! a linear RC's steady state it answers what the circuit answers in closed
//! form: the `pac` and `hbac` drive is the source carrying `pacmag=`, and the
//! `pnoise` and `hbnoise` output is the resistor's thermal noise, shaped by
//! the capacitor. The `hbac` and `hbnoise` take Spectre's default sideband
//! bound, the `hb`'s harmonics, which the `hb` keeps enough harmonics for.
//! The `hbxf` reads every source's transfer, which around a linear circuit
//! is the drive's own transfer at its own frequency and nothing converted
//! from another sideband. An `hb` of several tones runs quasi-periodic, and
//! the `hbac`, `hbnoise` and `hbxf` after it read where Spectre reads.

use std::f64::consts::TAU;
use std::path::Path;

use num_complex::Complex64;
use rspice_core::ResourceLimits;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::pac::{PacConfig, PacResult};
use rspice_core::analysis::pss::PssConfig;
use rspice_core::engine::{Engine, PeriodicNoiseResult, QpssConfig};
use rspice_core::execution::DeckPlan;
use rspice_core::netlist::{AnalysisCommand, Netlist, PeriodicSourceSelector};

const K_B: f64 = 1.380649e-23;
const T_REF: f64 = 300.15;
const R: f64 = 1.0e3;
const C: f64 = 1.0e-9;
const PACMAG: f64 = 0.5;

const DECK: &str = "simulator lang=spectre\n\
    VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" pacmag=0.5\n\
    R1 (in out) resistor r=1k\n\
    C1 (out 0) capacitor c=1n\n\
    pss1 pss fund=1M harms=8\n\
    pac1 pac start=10k stop=1M dec=3 maxsideband=2\n\
    pn1 (out 0) pnoise start=10k stop=1M dec=3 maxsideband=2\n\
    hb1 hb funds=[\"frf\"] maxharms=[8]\n\
    hbac1 hbac start=10k stop=1M dec=3\n\
    hn1 (out 0) hbnoise start=10k stop=1M dec=3\n\
    hx1 (out 0) hbxf start=10k stop=1M dec=3\n";

/// The RC's transfer from the drive to `out`.
fn transfer(frequency: f64) -> Complex64 {
    1.0 / Complex64::new(1.0, TAU * frequency * R * C)
}

/// The resistor's thermal noise at `out`, in V²/Hz.
fn thermal_noise(frequency: f64) -> f64 {
    4.0 * K_B * T_REF * R / (1.0 + (TAU * frequency * R * C).powi(2))
}

/// How close each carrier's answer is: harmonic balance is exact for a
/// linear circuit, while shooting integrates its period in steps.
fn tolerance(source: PeriodicSourceSelector) -> f64 {
    match source {
        PeriodicSourceSelector::Hb => 1e-6,
        _ => 1e-3,
    }
}

fn assert_drives_the_pacmag_source(result: &PacResult, tolerance: f64) {
    assert_eq!(result.pac_magnitude, PACMAG);
    assert_eq!(result.output_node, None, "no output was named");
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("every node is reported");
    for (index, &frequency) in result.frequencies.iter().enumerate() {
        let response = result
            .get_sideband_data(index, 0)
            .expect("sideband zero is reported")
            .node_voltages[out];
        let expected = transfer(frequency);
        assert!(
            (response - expected).norm() <= tolerance * expected.norm(),
            "at {frequency} Hz: {response} against {expected}"
        );
    }
}

#[test]
fn spectre_periodic_statements_run_around_the_steady_state_before_them() {
    let netlist = Netlist::parse_with_path(DECK, Path::new("spectre_periodic.scs"))
        .unwrap_or_else(|error| panic!("the Spectre deck lowers: {error}"));
    DeckPlan::from_netlist(&netlist, &ResourceLimits::default())
        .expect("each small-signal analysis binds to the steady state before it");

    let engine = Engine::default();
    let mut shooting = None;
    let mut harmonic_balance = None;
    let mut ran = Vec::new();
    for analysis in &netlist.analyses {
        match analysis {
            AnalysisCommand::Pss(card) => {
                shooting = Some(
                    engine
                        .run_pss_operating_point_with_abort(
                            &netlist,
                            PssConfig::from(card.as_ref()),
                            &NoAbort,
                        )
                        .expect("pss solves"),
                );
            }
            AnalysisCommand::Hb(card) => {
                let config = HbConfig::from_hb_card(card, &netlist.options).expect("hb configures");
                harmonic_balance = Some(
                    engine
                        .run_hb_with_abort(&netlist, config, &NoAbort)
                        .expect("hb solves"),
                );
            }
            AnalysisCommand::Pac(card) => {
                let config = PacConfig::from(card.as_ref());
                let result = match card.source {
                    PeriodicSourceSelector::Pss => engine.run_pac_from_pss_with_abort(
                        &netlist,
                        config,
                        shooting.as_ref().expect("a pss precedes the pac"),
                        &NoAbort,
                    ),
                    PeriodicSourceSelector::Hb => engine.run_pac_from_hb_with_abort(
                        &netlist,
                        config,
                        &harmonic_balance
                            .as_ref()
                            .expect("an hb precedes the hbac")
                            .operating_point,
                        &NoAbort,
                    ),
                    other => panic!("a Spectre pac names its carrier, not {other:?}"),
                }
                .expect("periodic AC solves");
                assert_drives_the_pacmag_source(&result.result, tolerance(card.source));
                ran.push(format!(".PAC FROM={:?}", card.source));
            }
            AnalysisCommand::Pnoise(card) => {
                let result = match card.source {
                    PeriodicSourceSelector::Pss => engine.run_pnoise_card_from_pss_with_abort(
                        &netlist,
                        card,
                        shooting.as_ref().expect("a pss precedes the pnoise"),
                        &NoAbort,
                    ),
                    PeriodicSourceSelector::Hb => engine.run_pnoise_card_from_hb_with_abort(
                        &netlist,
                        card,
                        &harmonic_balance
                            .as_ref()
                            .expect("an hb precedes the hbnoise")
                            .operating_point,
                        &NoAbort,
                    ),
                    other => panic!("a Spectre pnoise names its carrier, not {other:?}"),
                }
                .expect("periodic noise solves");
                let PeriodicNoiseResult::Driven { result, .. } = result else {
                    panic!("a driven steady state folds driven noise");
                };
                for (index, &frequency) in result.frequencies.iter().enumerate() {
                    let expected = thermal_noise(frequency);
                    let noise = result.output_noise[index];
                    assert!(
                        (noise / expected - 1.0).abs() <= tolerance(card.source),
                        "at {frequency} Hz: {noise:e} against {expected:e} V²/Hz"
                    );
                }
                ran.push(format!(".PNOISE FROM={:?}", card.source));
            }
            AnalysisCommand::Hbxf(card) => {
                let result = engine
                    .run_hbxf_card_from_hb_with_abort(
                        &netlist,
                        card,
                        &harmonic_balance
                            .as_ref()
                            .expect("an hb precedes the hbxf")
                            .operating_point,
                        &NoAbort,
                    )
                    .expect("every-source transfer solves");
                let drive = result
                    .sources
                    .iter()
                    .position(|source| source.name.eq_ignore_ascii_case("VVRF"))
                    .expect("every source is reported");
                assert_eq!(
                    result.sidebands,
                    (-8..=8).collect::<Vec<_>>(),
                    "Spectre's default reads as many sidebands as the hb keeps harmonics"
                );
                for (point, &frequency) in result.output_frequencies_hz.iter().enumerate() {
                    for (index, &sideband) in result.sidebands.iter().enumerate() {
                        let gain = result.transfer(point, drive, index).expect("reported");
                        let expected = if sideband == 0 {
                            transfer(frequency)
                        } else {
                            Complex64::new(0.0, 0.0)
                        };
                        assert!(
                            (gain - expected).norm() <= 1e-6 * transfer(frequency).norm(),
                            "sideband {sideband} at {frequency} Hz: {gain} against {expected}"
                        );
                    }
                }
                ran.push(".PXF SOURCES=ALL".to_owned());
            }
            other => panic!("the deck holds periodic analyses only, not {other:?}"),
        }
    }
    assert_eq!(
        ran,
        [
            ".PAC FROM=Pss",
            ".PNOISE FROM=Pss",
            ".PAC FROM=Hb",
            ".PNOISE FROM=Hb",
            ".PXF SOURCES=ALL"
        ]
    );
}

/// Two tones driving one RC through equal resistors: the noise at `out` is
/// the thermal noise of the two in parallel, at whatever frequency the
/// output is read, and a linear circuit folds in nothing from the other
/// sidebands.
const TWO_TONE_DECK: &str = "simulator lang=spectre\n\
    VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" pacmag=0.5\n\
    VLO (lo 0) vsource type=sine ampl=0.2 freq=1.1M fundname=\"flo\"\n\
    R1 (in out) resistor r=1k\n\
    R2 (lo out) resistor r=1k\n\
    C1 (out 0) capacitor c=1n\n\
    hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
    hn1 (out 0) hbnoise start=10k stop=1M dec=3\n\
    hn2 (out 0) hbnoise start=10k stop=100k dec=3 sweeptype=relative relharmvec=[1 0] \
    maxsideband=1\n\
    hx1 (out 0) hbxf start=10k stop=1M dec=3 maxsideband=1\n\
    ha1 hbac start=10k stop=1M dec=3 maxsideband=1\n";

#[test]
fn a_several_tone_spectre_hb_runs_quasi_periodic_with_its_noise_at_the_output_frequency() {
    let netlist = Netlist::parse_with_path(TWO_TONE_DECK, Path::new("two_tone.scs"))
        .unwrap_or_else(|error| panic!("the Spectre deck lowers: {error}"));
    DeckPlan::from_netlist(&netlist, &ResourceLimits::default())
        .expect("each small-signal analysis binds to the steady state before it");

    let parallel = R / 2.0;
    let thermal = |frequency: f64| {
        4.0 * K_B * T_REF * parallel / (1.0 + (TAU * frequency * parallel * C).powi(2))
    };
    let engine = Engine::default();
    let mut steady_state = None;
    let mut read = Vec::new();
    for analysis in &netlist.analyses {
        match analysis {
            AnalysisCommand::Qpss(card) => {
                let config = QpssConfig::from_qpss_card(card).expect("qpss configures");
                steady_state = Some(
                    engine
                        .run_qpss_with_abort(&netlist, config, &NoAbort)
                        .expect("qpss solves"),
                );
            }
            AnalysisCommand::Qpnoise(card) => {
                let result = engine
                    .run_qpnoise_card_from_qpss_with_abort(
                        &netlist,
                        card,
                        steady_state.as_ref().expect("a qpss precedes the qpnoise"),
                        &NoAbort,
                    )
                    .expect("quasi-periodic noise solves");
                let frequencies = &result.outputs[0].frequencies_hz;
                for (index, &frequency) in frequencies.iter().enumerate() {
                    let expected = thermal(frequency);
                    let noise = result.total_covariances[index].values[0].re;
                    assert!(
                        (noise / expected - 1.0).abs() <= 1e-6,
                        "at {frequency} Hz: {noise:e} against {expected:e} V²/Hz"
                    );
                }
                read.push((frequencies[0], frequencies[frequencies.len() - 1]));
            }
            AnalysisCommand::Qpxf(card) => {
                let result = engine
                    .run_qpxf_card_from_qpss_with_abort(
                        &netlist,
                        card,
                        steady_state.as_ref().expect("a qpss precedes the qpxf"),
                        &NoAbort,
                    )
                    .expect("quasi-periodic transfer solves");
                // Each drive reaches `out` through its resistor against the
                // other and the capacitor, at its own frequency only.
                let gain =
                    |frequency: f64| 0.5 / Complex64::new(1.0, TAU * frequency * parallel * C);
                let frequencies = &result.metadata.output_frequencies_hz;
                let mut read_from = Vec::new();
                for transfer in &result.transfers {
                    let source = &result.metadata.input_sources[transfer.input_source].name;
                    let direct = transfer.input_lattice.iter().all(|&harmonic| harmonic == 0);
                    for (&frequency, &value) in frequencies.iter().zip(&transfer.values) {
                        let expected = if direct {
                            gain(frequency)
                        } else {
                            Complex64::new(0.0, 0.0)
                        };
                        assert!(
                            (value - expected).norm() <= 1e-6 * gain(frequency).norm(),
                            "{source} at {:?}, {frequency} Hz: {value} against {expected}",
                            transfer.input_lattice
                        );
                    }
                    read_from.push((source.to_ascii_uppercase(), transfer.input_lattice.clone()));
                }
                // The first tone's sidebands within maxsideband, every other
                // tone's within its harmonics, from both sources.
                let mut expected = Vec::new();
                for source in ["VVLO", "VVRF"] {
                    for first in -1..=1 {
                        for second in -2..=2 {
                            expected.push((source.to_owned(), vec![first, second]));
                        }
                    }
                }
                read_from.sort();
                assert_eq!(read_from, expected);
            }
            AnalysisCommand::Qpac(card) => {
                let result = engine
                    .run_qpac_card_from_qpss_with_abort(
                        &netlist,
                        card,
                        steady_state.as_ref().expect("a qpss precedes the qpac"),
                        &NoAbort,
                    )
                    .expect("quasi-periodic small-signal solves");
                let metadata = &result.metadata;
                let out = metadata
                    .node_names
                    .iter()
                    .position(|node| node.eq_ignore_ascii_case("out"))
                    .expect("out is a node");
                let drive = metadata.drive();
                // `out` follows the drive at its own frequency, through the
                // resistors and the capacitor, and at no other sideband.
                let mut reported = Vec::new();
                for index in metadata.sideband_tuples() {
                    let tuple = &metadata.tuples[index];
                    let own = tuple.iter().all(|&harmonic| harmonic == 0);
                    for solution in &result.unit_solutions {
                        let frequency = solution.offset_hz;
                        let value = solution.spectra[out][index] * drive;
                        let expected = if own {
                            PACMAG * 0.5 / Complex64::new(1.0, TAU * frequency * parallel * C)
                        } else {
                            Complex64::new(0.0, 0.0)
                        };
                        assert!(
                            (value - expected).norm() <= 1e-6 * PACMAG * 0.5,
                            "{tuple:?} at {frequency} Hz: {value} against {expected}"
                        );
                    }
                    reported.push(tuple.clone());
                }
                // The first tone's sidebands within maxsideband of the
                // drive's, every other tone's within its harmonics.
                let mut expected = Vec::new();
                for first in -1..=1 {
                    for second in -2..=2 {
                        expected.push(vec![first, second]);
                    }
                }
                reported.sort();
                assert_eq!(reported, expected);
            }
            other => panic!("the deck holds quasi-periodic analyses only, not {other:?}"),
        }
    }
    // The absolute sweep reads the output at the swept frequency; the
    // relative one at its offset from the first tone.
    let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * b;
    assert_eq!(read.len(), 2, "{read:?}");
    assert!(close(read[0].0, 10e3) && close(read[0].1, 1e6), "{read:?}");
    assert!(
        close(read[1].0, 1.1e6 + 10e3) && close(read[1].1, 1.1e6 + 100e3),
        "{read:?}"
    );
}
