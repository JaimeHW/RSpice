//! A deck's `.PSP`, `.HBSP` and `.QPSP` cards, run on the manual deck route
//! as the specifications they queue, read the numbers the engine's own card
//! reads, each to 1e-12 of the largest, linearized about the very steady
//! state the deck's run solved.
use super::*;
use crate::execution::PreparedRunAuthorization;
use crate::results::SimulationResult;
use crate::runner::SimulationRunner;
use num_complex::Complex64;
use rspice_core::NoAbort;
use rspice_core::netlist::{AnalysisCommand, Netlist, PspCarrier};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A diode the LO pumps, between two 50 ohm ports.
const MIXER: &str = "pumped ports\n\
VVLO lo 0 SIN(0.6 0.3 1Meg 0 0 0)\n\
R0 lo a 100\n\
D1 a 0 dm\n\
R1 p1 a 50\n\
R2 a p2 50\n\
PP1 p1 0 PORT=1 Z0=50 DC 0\n\
PP2 p2 0 PORT=2 Z0=50 DC 0\n\
.model dm d(is=1e-14 cjo=1p)\n";

/// Two clocks multiplying the wave entering port 1 onto port 2.
const MULTIPLIER: &str = "QPSP multiplier\n\
P1 a 0 portnum=1 z0=50\n\
RA a 0 50\n\
V1 c1 0 SIN(0 1 1MEG)\n\
V2 c2 0 SIN(0 1 1.4142135623730951MEG)\n\
B1 0 b I=0.01*V(a)*V(c1)*V(c2)\n\
RB b 0 50\n\
P2 b 0 portnum=2 z0=50\n";

/// The circuit the manual run of `deck` solves, as its runner reads it, and
/// every result the run publishes, in the order it runs.
fn run_deck(deck: &str) -> (Netlist, Vec<SimulationResult>) {
    let fixture = ManualDeckFixture::default();
    let path = std::env::temp_dir()
        .join("rspice-deck-scattering")
        .join("deck.cir");
    let snapshot = build_prepared_manual_deck(&fixture.inputs(), manual(deck, &path))
        .unwrap_or_else(|error| panic!("the deck prepares: {error}"));
    // The circuit at the run's 27 degrees, as a periodic consumer reads it
    // under the environment its steady state retained.
    let source = snapshot.executable_netlist();
    let mut netlist =
        crate::netlist_preparation::parse_runner_netlist_with_resource_limits_and_abort(
            &crate::netlist_preparation::source_with_run_temperature_with_abort(
                source, 27.0, &NoAbort,
            )
            .expect("the run's temperature"),
            None,
            rspice_core::ResourceLimits::default(),
            &NoAbort,
        )
        .expect("the run's circuit parses");
    netlist.source_text = Some(source.to_owned());
    netlist.options.temp = Some(27.0);
    let dispatch = PreparedRunAuthorization::default()
        .authorize_campaign_member(snapshot)
        .unwrap();
    let mut artifacts = HashMap::new();
    let mut results = Vec::new();
    let mut runner = SimulationRunner::new();
    let mut pending = dispatch.into_tasks();
    while let Some(task) = pending.pop_front() {
        let identity = task.instance_id();
        let dispatch = task.resolve_dependency_artifacts(&artifacts).unwrap();
        let producer = dispatch.artifact_producer().unwrap();
        runner.start_prepared(dispatch, false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(120);
        let result = loop {
            if let Some(result) = runner.poll_result() {
                break result.unwrap_or_else(|error| panic!("{identity}: {error}"));
            }
            assert!(Instant::now() < deadline, "the deck's task did not finish");
            std::thread::sleep(Duration::from_millis(1));
        };
        let checkpoints = runner.take_task_transient_checkpoints();
        if let Some(artifact) = producer
            .capture_with_transient_checkpoints(&result, &checkpoints, &pending)
            .unwrap()
        {
            artifacts.insert(identity, artifact);
        }
        results.push(result);
    }
    (netlist, results)
}

/// The engine a periodic consumer of `netlist` solves on: the deck's options
/// resolved, at the steady state's own `tolerance`.
fn periodic_engine(netlist: &Netlist, tolerance: f64) -> rspice_core::Engine {
    let mut config = rspice_core::resolve_simulation_config(
        &rspice_core::SimulationConfig::default(),
        Some(&netlist.options),
        &rspice_core::SimulationConfigOverrides::default(),
    );
    config.tolerance = tolerance;
    rspice_core::Engine::try_new_with_resolved_config(config).expect("the engine settings")
}

/// The network the run published: the one result holding `S21`.
fn network(results: &[SimulationResult]) -> &HashMap<String, crate::results::SampledWaveform> {
    results
        .iter()
        .find_map(|result| match result {
            SimulationResult::Ac { waveforms, .. } if waveforms.contains_key("S21") => {
                Some(waveforms)
            }
            _ => None,
        })
        .expect("the run publishes its network")
}

/// One coefficient as the run published it: the complex value of the trace
/// `name` at offset `point`.
fn published(
    network: &HashMap<String, crate::results::SampledWaveform>,
    name: &str,
    point: usize,
) -> Complex64 {
    let wave = network
        .get(name)
        .unwrap_or_else(|| panic!("the run publishes {name}"));
    Complex64::new(
        wave.y_values
            .sample(point)
            .expect("a value at every offset"),
        wave.y_imag.as_ref().expect("a complex coefficient")[point],
    )
}

/// Every `(card, deck)` pair agrees to 1e-12 of the largest card value.
fn assert_agree(label: &str, pairs: &[(Complex64, Complex64)]) {
    let scale = pairs
        .iter()
        .map(|(card, _)| card.norm())
        .fold(0.0, f64::max);
    assert!(scale > 0.0, "{label} reads nothing");
    for (index, (card, deck)) in pairs.iter().enumerate() {
        assert!(
            (card - deck).norm() <= 1e-12 * scale,
            "{label} coefficient {index}: card {card}, deck {deck}"
        );
    }
}

#[test]
fn a_decks_periodic_scattering_card_runs_to_the_numbers_its_card_reads() {
    for (label, cards) in [
        (
            ".PSP",
            ".PSS FUND=1Meg\n.PSP LIN 4 10k 100k PORTS=(2,1) MAXSIDEBAND=2\n.end\n",
        ),
        (
            ".HBSP",
            ".HB 1Meg HARMS=8 SOURCE1=VVLO\n.HBSP LIN 4 10k 100k MAXSIDEBAND=2 FROM=HB\n.end\n",
        ),
    ] {
        let deck = format!("{MIXER}{cards}");
        let (circuit, results) = run_deck(&deck);
        let authored = Netlist::parse(&deck).unwrap();
        let Some(card) = authored
            .analyses
            .iter()
            .find_map(|analysis| match analysis {
                AnalysisCommand::Psp(card) => Some(card),
                _ => None,
            })
        else {
            panic!("{label}: the deck holds its card");
        };
        let read = match card.carrier {
            PspCarrier::Shooting => {
                let Some(point) = results.iter().find_map(|result| match result {
                    SimulationResult::Transient {
                        periodic_state: Some(point),
                        ..
                    } => Some(point),
                    _ => None,
                }) else {
                    panic!("{label}: the PSS keeps its steady state");
                };
                periodic_engine(&circuit, point.config().tolerance)
                    .run_psp_card_from_pss_with_abort(&circuit, card, point, &NoAbort)
            }
            PspCarrier::HarmonicBalance => {
                let Some(point) = results.iter().find_map(|result| match result {
                    SimulationResult::HarmonicBalance {
                        operating_point, ..
                    } => Some(operating_point),
                    _ => None,
                }) else {
                    panic!("{label}: the HB keeps its steady state");
                };
                periodic_engine(&circuit, point.config().tolerance)
                    .run_hbsp_card_from_hb_with_abort(&circuit, card, point, &NoAbort)
            }
        }
        .expect("the card route solves");
        let network = network(&results);
        let bands = usize::try_from(read.sideband_max - read.sideband_min + 1).unwrap();
        let mut pairs = Vec::new();
        for (point, matrix) in read.data.iter().enumerate() {
            for output in 0..read.ports.len() {
                for input in 0..read.ports.len() {
                    for out_band in 0..bands {
                        for in_band in 0..bands {
                            let name = format!(
                                "S{}{}[k={:+},m={:+}]",
                                output + 1,
                                input + 1,
                                read.sideband_min + out_band as i32,
                                read.sideband_min + in_band as i32
                            );
                            pairs.push((
                                matrix.get(
                                    output * bands + out_band + 1,
                                    input * bands + in_band + 1,
                                ),
                                published(network, &name, point),
                            ));
                        }
                    }
                }
            }
        }
        // Two ports, five sidebands each, four offsets.
        assert_eq!(pairs.len(), 4 * 10 * 10, "{label}");
        assert_agree(label, &pairs);
    }
}

#[test]
fn a_decks_quasi_periodic_scattering_card_runs_to_the_numbers_its_card_reads() {
    let deck = format!(
        "{MULTIPLIER}.QPSS 1MEG 1.4142135623730951MEG HARMS=1\n\
         .QPSP LIST=(0,210k) PORTS=(2,1) LATTICES=((0,0),(1,1),(1,-1))\n.end\n"
    );
    let (circuit, results) = run_deck(&deck);
    let authored = Netlist::parse(&deck).unwrap();
    let Some(card) = authored
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpsp(card) => Some(card),
            _ => None,
        })
    else {
        panic!("the deck holds its card");
    };
    let Some(point) = results.iter().find_map(|result| match result {
        SimulationResult::Qpss {
            operating_point, ..
        } => Some(operating_point),
        _ => None,
    }) else {
        panic!("the QPSS keeps its steady state");
    };
    let read = periodic_engine(&circuit, point.config().solver.relative_tolerance)
        .run_qpsp_card_from_qpss_with_abort(&circuit, card, point, &NoAbort)
        .expect("the card route solves");
    let network = network(&results);
    let mut pairs = Vec::new();
    for point in 0..read.scattering.len() {
        for output in 0..read.ports.len() {
            for input in 0..read.ports.len() {
                for out_lattice in 0..read.lattices.len() {
                    for in_lattice in 0..read.lattices.len() {
                        pairs.push((
                            read.coefficient(point, output, out_lattice, input, in_lattice),
                            published(
                                network,
                                &read.trace_name(output, out_lattice, input, in_lattice),
                                point,
                            ),
                        ));
                    }
                }
            }
        }
    }
    // Two ports, three sidebands each, two offsets.
    assert_eq!(pairs.len(), 2 * 6 * 6);
    assert_agree(".QPSP", &pairs);
}
