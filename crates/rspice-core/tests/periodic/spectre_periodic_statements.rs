//! A Spectre deck's periodic statements run as the cards they lower to.
//!
//! Each small-signal analysis binds to the steady state before it, and around
//! a linear RC's steady state it answers what the circuit answers in closed
//! form: the `pac` and `hbac` drive is the source carrying `pacmag=`, and the
//! `pnoise` and `hbnoise` output is the resistor's thermal noise, shaped by
//! the capacitor. The `hbac` and `hbnoise` take Spectre's default sideband
//! bound, the `hb`'s harmonics, which the `hb` keeps enough harmonics for.

use std::f64::consts::TAU;
use std::path::Path;

use num_complex::Complex64;
use rspice_core::ResourceLimits;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::pac::{PacConfig, PacResult};
use rspice_core::analysis::pss::PssConfig;
use rspice_core::engine::{Engine, PeriodicNoiseResult};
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
    hn1 (out 0) hbnoise start=10k stop=1M dec=3\n";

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
            other => panic!("the deck holds periodic analyses only, not {other:?}"),
        }
    }
    assert_eq!(
        ran,
        [
            ".PAC FROM=Pss",
            ".PNOISE FROM=Pss",
            ".PAC FROM=Hb",
            ".PNOISE FROM=Hb"
        ]
    );
}
