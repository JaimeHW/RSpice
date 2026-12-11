//! A Spectre deck's ports, current probes, S-parameter and loop-gain
//! analyses, and quasi-periodic analyses run as the SPICE cards that state
//! them. Each Spectre deck below answers what its hand-written SPICE spelling
//! answers, to 1e-12 relative, analysis by analysis; and a port answers what
//! Spectre's port means: each level it states is the voltage it puts across
//! a load equal to its reference resistance, and its S-parameters are
//! referred to that resistance.

use std::path::Path;

use num_complex::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::pac::PacConfig;
use rspice_core::analysis::pss::PssConfig;
use rspice_core::analysis::stb::StbConfig;
use rspice_core::engine::{Engine, HbAnalysisResult, QpssConfig, SimulationConfig};
use rspice_core::netlist::{
    AnalysisCommand, Netlist, PeriodicSourceSelector, PspCarrier, StbCarrier,
};

fn spectre(name: &str, source: &str) -> Netlist {
    Netlist::parse_with_path(
        &format!("simulator lang=spectre\n{source}"),
        Path::new(&format!("{name}.scs")),
    )
    .unwrap_or_else(|error| panic!("the Spectre deck '{name}' lowers: {error}"))
}

fn spice(name: &str, source: &str) -> Netlist {
    Netlist::parse(&format!("{name} in SPICE\n{source}.end\n"))
        .unwrap_or_else(|error| panic!("the SPICE deck '{name}' parses: {error}"))
}

/// Every number each small-signal analysis of `netlist` answers, one list for
/// each, solved around the steady state before it.
fn answers(netlist: &Netlist) -> Vec<(String, Vec<Complex64>)> {
    let engine = Engine::default();
    let real = |value: f64| Complex64::new(value, 0.0);
    let mut harmonic_balance: Option<HbAnalysisResult> = None;
    let mut shooting = None;
    let mut quasi_periodic = None;
    let mut answers = Vec::new();
    for analysis in &netlist.analyses {
        match analysis {
            AnalysisCommand::Sp { .. } => {
                let run = engine
                    .run_sp_with_abort(netlist, analysis, &NoAbort)
                    .expect(".SP runs");
                let ports = run.scattering.num_ports;
                let values = run
                    .scattering
                    .data
                    .iter()
                    .flat_map(|matrix| {
                        let mut values = vec![real(matrix.frequency)];
                        for row in 1..=ports {
                            for column in 1..=ports {
                                values.push(matrix.get(row, column));
                            }
                        }
                        values
                    })
                    .collect();
                answers.push((".SP".to_owned(), values));
            }
            AnalysisCommand::Stb { carrier, .. } => {
                let config = StbConfig::try_from(analysis).expect("the card is a configuration");
                let run = match carrier {
                    StbCarrier::OperatingPoint => {
                        engine.run_stb_with_abort(netlist, config, &NoAbort)
                    }
                    StbCarrier::HarmonicBalance => engine.run_stb_from_hb_with_abort(
                        netlist,
                        config,
                        &harmonic_balance
                            .as_ref()
                            .expect("an hb precedes the loop gain")
                            .operating_point,
                        &NoAbort,
                    ),
                    StbCarrier::Shooting => engine.run_stb_from_pss_with_abort(
                        netlist,
                        config,
                        shooting.as_ref().expect("a pss precedes the loop gain"),
                        &NoAbort,
                    ),
                }
                .expect(".STB runs");
                let values = run
                    .frequencies
                    .iter()
                    .map(|&frequency| real(frequency))
                    .chain(run.loop_gains.iter().copied())
                    .collect();
                answers.push((format!(".STB {carrier:?}"), values));
            }
            // `.PSTB` answers what `.STB FROM=PSS` answers.
            AnalysisCommand::Pstb(card) => {
                let run = engine
                    .run_pstb_card_from_pss_with_abort(
                        netlist,
                        card,
                        shooting.as_ref().expect("a pss precedes the loop gain"),
                        &NoAbort,
                    )
                    .expect(".PSTB runs");
                let values = run
                    .frequencies
                    .iter()
                    .map(|&frequency| real(frequency))
                    .chain(run.loop_gains.iter().copied())
                    .collect();
                answers.push((format!(".STB {:?}", StbCarrier::Shooting), values));
            }
            AnalysisCommand::Hb(card) => {
                let config = HbConfig::from_hb_card(card, &netlist.options).expect("hb configures");
                harmonic_balance = Some(
                    engine
                        .run_hb_with_abort(netlist, config, &NoAbort)
                        .expect("hb solves"),
                );
            }
            AnalysisCommand::Pss(card) => {
                shooting = Some(
                    engine
                        .run_pss_operating_point_with_abort(
                            netlist,
                            PssConfig::from(card.as_ref()),
                            &NoAbort,
                        )
                        .expect("pss solves"),
                );
            }
            AnalysisCommand::Pac(card) => {
                let run = engine
                    .run_pac_from_pss_with_abort(
                        netlist,
                        PacConfig::from(card.as_ref()),
                        shooting.as_ref().expect("a pss precedes the pac"),
                        &NoAbort,
                    )
                    .expect("periodic AC solves");
                let result = &run.result;
                let values = (0..result.frequencies.len())
                    .flat_map(|index| {
                        let mut values = vec![real(result.frequencies[index])];
                        values.extend(
                            result
                                .get_sideband_data(index, 0)
                                .expect("sideband zero is reported")
                                .node_voltages
                                .iter()
                                .copied(),
                        );
                        values
                    })
                    .collect();
                answers.push((".PAC".to_owned(), values));
            }
            AnalysisCommand::Hbxf(card) => {
                let run = match card.source {
                    PeriodicSourceSelector::Pss => engine.run_hbxf_card_from_pss_with_abort(
                        netlist,
                        card,
                        shooting.as_ref().expect("a pss precedes the transfers"),
                        &NoAbort,
                    ),
                    _ => engine.run_hbxf_card_from_hb_with_abort(
                        netlist,
                        card,
                        &harmonic_balance
                            .as_ref()
                            .expect("an hb precedes the transfers")
                            .operating_point,
                        &NoAbort,
                    ),
                }
                .expect("every-source transfer solves");
                let mut values = Vec::new();
                for (point, &frequency) in run.output_frequencies_hz.iter().enumerate() {
                    values.push(real(frequency));
                    for source in 0..run.sources.len() {
                        for sideband in 0..run.sidebands.len() {
                            values.push(run.transfer(point, source, sideband).expect("reported"));
                        }
                    }
                }
                answers.push((".PXF SOURCES=ALL".to_owned(), values));
            }
            AnalysisCommand::Qpss(card) => {
                let config = QpssConfig::from_qpss_card(card).expect("qpss configures");
                quasi_periodic = Some(
                    engine
                        .run_qpss_with_abort(netlist, config, &NoAbort)
                        .expect("qpss solves"),
                );
            }
            AnalysisCommand::Qpac(card) => {
                let result = engine
                    .run_qpac_card_from_qpss_with_abort(
                        netlist,
                        card,
                        quasi_periodic.as_ref().expect("a qpss precedes the qpac"),
                        &NoAbort,
                    )
                    .expect("quasi-periodic AC solves");
                let values = result
                    .unit_solutions
                    .iter()
                    .flat_map(|solution| {
                        std::iter::once(real(solution.offset_hz))
                            .chain(solution.spectra.iter().flatten().copied())
                    })
                    .collect();
                answers.push((".QPAC".to_owned(), values));
            }
            AnalysisCommand::Qpnoise(card) => {
                let result = engine
                    .run_qpnoise_card_from_qpss_with_abort(
                        netlist,
                        card,
                        quasi_periodic
                            .as_ref()
                            .expect("a qpss precedes the qpnoise"),
                        &NoAbort,
                    )
                    .expect("quasi-periodic noise solves");
                let values = result
                    .outputs
                    .iter()
                    .flat_map(|output| output.frequencies_hz.iter().map(|&f| real(f)))
                    .chain(
                        result
                            .total_covariances
                            .iter()
                            .flat_map(|covariance| covariance.values.iter().copied()),
                    )
                    .collect();
                answers.push((".QPNOISE".to_owned(), values));
            }
            AnalysisCommand::Qpxf(card) => {
                let result = engine
                    .run_qpxf_card_from_qpss_with_abort(
                        netlist,
                        card,
                        quasi_periodic.as_ref().expect("a qpss precedes the qpxf"),
                        &NoAbort,
                    )
                    .expect("quasi-periodic transfer solves");
                let values = result
                    .transfers
                    .iter()
                    .flat_map(|transfer| {
                        transfer
                            .input_lattice
                            .iter()
                            .map(|&harmonic| real(f64::from(harmonic)))
                            .chain(transfer.values.iter().copied())
                            .collect::<Vec<_>>()
                    })
                    .collect();
                answers.push((".QPXF".to_owned(), values));
            }
            AnalysisCommand::Qpsp(card) => {
                let result = engine
                    .run_qpsp_card_from_qpss_with_abort(
                        netlist,
                        card,
                        quasi_periodic.as_ref().expect("a qpss precedes the qpsp"),
                        &NoAbort,
                    )
                    .expect("quasi-periodic S-parameters solve");
                let values = result
                    .ports
                    .iter()
                    .map(|_| real(1.0))
                    .chain(result.scattering.iter().flatten().copied())
                    .collect();
                answers.push((".QPSP".to_owned(), values));
            }
            AnalysisCommand::Psp(card) => {
                let result = match card.carrier {
                    PspCarrier::Shooting => engine.run_psp_card_from_pss_with_abort(
                        netlist,
                        card,
                        shooting.as_ref().expect("a pss precedes the psp"),
                        &NoAbort,
                    ),
                    PspCarrier::HarmonicBalance => engine.run_hbsp_card_from_hb_with_abort(
                        netlist,
                        card,
                        &harmonic_balance
                            .as_ref()
                            .expect("an hb precedes the hbsp")
                            .operating_point,
                        &NoAbort,
                    ),
                }
                .expect("periodic S-parameters solve");
                let sidebands = usize::try_from(result.sideband_max - result.sideband_min + 1)
                    .expect("a sideband window");
                let channels = result.ports.len() * sidebands;
                let values = result
                    .data
                    .iter()
                    .flat_map(|matrix| {
                        let mut values = vec![real(matrix.frequency)];
                        for row in 1..=channels {
                            for column in 1..=channels {
                                values.push(matrix.get(row, column));
                            }
                        }
                        values
                    })
                    .collect();
                answers.push((card.carrier.directive().to_owned(), values));
            }
            other => panic!("the deck holds no {other:?}"),
        }
    }
    answers
}

/// Assert that the Spectre deck answers what its SPICE spelling answers, each
/// number to 1e-12 of the largest its analysis answers.
fn assert_same_answers(name: &str, spectre_deck: &str, spice_deck: &str) {
    let lowered = answers(&spectre(name, spectre_deck));
    let written = answers(&spice(name, spice_deck));
    assert_eq!(
        lowered.iter().map(|(kind, _)| kind).collect::<Vec<_>>(),
        written.iter().map(|(kind, _)| kind).collect::<Vec<_>>(),
        "{name}"
    );
    for ((kind, lowered), (_, written)) in lowered.iter().zip(&written) {
        assert_eq!(lowered.len(), written.len(), "{name} {kind}");
        let scale = written.iter().map(|value| value.norm()).fold(0.0, f64::max);
        assert!(scale > 0.0, "{name} {kind} answers nothing");
        for (index, (lowered, written)) in lowered.iter().zip(written).enumerate() {
            assert!(
                (lowered - written).norm() <= 1e-12 * scale,
                "{name} {kind} answer {index}: {lowered} against {written}"
            );
        }
    }
}

#[test]
fn a_two_port_spectre_sp_answers_what_the_same_circuit_with_port_elements_answers() {
    // A 25-50-25 tee between 50 Ohm ports, numbered by the sp's list.
    assert_same_answers(
        "tee",
        "P1 (p1 0) port num=1\n\
         P2 (p2 0) port num=2\n\
         R1 (p1 mid) resistor r=25\n\
         R2 (mid 0) resistor r=50\n\
         R3 (mid p2) resistor r=25\n\
         sp1 sp start=1e6 stop=3e6 lin=2 ports=[P2 P1]\n",
        "PP1 p1 0 PORT=2 Z0=50 DC 0\n\
         PP2 p2 0 PORT=1 Z0=50 DC 0\n\
         R1 p1 mid 25\n\
         R2 mid 0 50\n\
         R3 mid p2 25\n\
         .SP LIN 3 1e6 3e6\n",
    );
    // Spectre's lin= counts steps: lin=4 from 1 MHz to 2 MHz is five points
    // 250 kHz apart, which SPICE writes as LIN 5.
    // One port: each frequency answers itself and S11.
    let stepped = |deck: &Netlist| {
        answers(deck)[0]
            .1
            .chunks(2)
            .map(|matrix| matrix[0].re)
            .collect::<Vec<_>>()
    };
    let lowered = stepped(&spectre(
        "linear-steps",
        "P1 (p1 0) port num=1\nR1 (p1 0) resistor r=25\nsp1 sp start=1M stop=2M lin=4\n",
    ));
    let written = stepped(&spice(
        "linear-steps",
        "PP1 p1 0 PORT=1 Z0=50 DC 0\nR1 p1 0 25\n.SP LIN 5 1Meg 2Meg\n",
    ));
    assert_eq!(lowered, written);
    for (frequency, expected) in lowered.iter().zip([1.0e6, 1.25e6, 1.5e6, 1.75e6, 2.0e6]) {
        assert!(
            (frequency - expected).abs() <= 1e-12 * expected,
            "{lowered:?}"
        );
    }
    assert_eq!(lowered.len(), 5, "{lowered:?}");
    // A series resistor between 50 and 75 Ohm ports.
    assert_same_answers(
        "series",
        "P1 (p1 0) port num=1\n\
         P2 (p2 0) port num=2 r=75 ro=75\n\
         R1 (p1 p2) resistor r=50\n\
         sp1 sp start=1e6 stop=2e6 lin=2\n",
        "PP1 p1 0 PORT=1 Z0=50 DC 0\n\
         PP2 p2 0 PORT=2 Z0=75 DC 0\n\
         R1 p1 p2 50\n\
         .SP LIN 3 1e6 2e6\n",
    );

    // Each S-parameter is referred to its port's resistance.
    let netlist = spectre(
        "series-closed-form",
        "P1 (p1 0) port num=1\n\
         P2 (p2 0) port num=2 r=75 ro=75\n\
         R1 (p1 p2) resistor r=50\n\
         sp1 sp start=1e6 stop=2e6 lin=2\n",
    );
    let (_, values) = &answers(&netlist)[0];
    let (z1, z2, r) = (50.0_f64, 75.0_f64, 50.0_f64);
    let total = r + z1 + z2;
    let expected = [
        (r + z2 - z1) / total,
        2.0 * (z1 * z2).sqrt() / total,
        2.0 * (z1 * z2).sqrt() / total,
        (r + z1 - z2) / total,
    ];
    for matrix in values.chunks(5) {
        for (value, expected) in matrix[1..].iter().zip(expected) {
            assert!(
                (value - Complex64::new(expected, 0.0)).norm() <= 1e-9,
                "{value} against {expected}"
            );
        }
    }
}

/// Spectre's port makes its noise at 290 K unless it says otherwise, so a
/// 50 Ohm series resistor between 50 Ohm ports has the noise factor
/// 1 + T/290 K: 3 dB in a 290 K circuit, and more in a warmer one.
#[test]
fn a_spectre_sp_refers_its_noise_figure_to_a_290_kelvin_input_port() {
    let netlist = spectre(
        "series-noise",
        "P1 (p1 0) port num=1\n\
         P2 (p2 0) port num=2\n\
         R1 (p1 p2) resistor r=50\n\
         sp1 sp start=1e6 stop=2e6 lin=2 donoise=yes\n",
    );
    for (kelvin, expected) in [(290.0, 2.0), (300.0, 1.0 + 300.0 / 290.0)] {
        let engine = Engine::new(SimulationConfig {
            temperature: kelvin,
            ..SimulationConfig::default()
        });
        let run = engine
            .run_sp_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
            .expect(".SP runs");
        let two_port = run
            .port_noise
            .expect("donoise=yes computes port noise")
            .two_port
            .expect("two ports");
        assert_eq!(two_port.len(), 3);
        for point in &two_port {
            assert!(
                (point.noise_factor - expected).abs() <= 1e-9 * expected,
                "{kelvin} K: F = {}, closed form {expected}",
                point.noise_factor
            );
        }
    }
}

#[test]
fn a_spectre_loop_gain_breaks_its_loop_at_the_iprobe_it_names() {
    let loop_body = "E1 (eo 0 ctrl 0) vcvs gain=-2\n\
                     IPRB0 (eo x) iprobe\n\
                     R1 (x ctrl) resistor r=1k\n\
                     C1 (ctrl 0) capacitor c=159.154943091895n\n";
    let spice_loop = "E1 eo 0 ctrl 0 -2\n\
                      VIPRB0 eo x 0\n\
                      R1 x ctrl 1k\n\
                      C1 ctrl 0 159.154943091895n\n";
    assert_same_answers(
        "loop",
        &format!("{loop_body}stb1 stb start=10 stop=100k dec=20 probe=IPRB0\n"),
        &format!("{spice_loop}.STB DEC 20 10 100k PROBE=VIPRB0 LOOPGAIN=TRANSMISSION\n"),
    );
    // Around a one-tone hb's steady state.
    assert_same_answers(
        "pumped-loop",
        &format!(
            "VRF (drv 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\"\n\
             R9 (drv eo) resistor r=10k\n\
             {loop_body}\
             hb1 hb funds=[\"frf\"] maxharms=[4]\n\
             hs1 hbstb start=10 stop=100k dec=20 probe=IPRB0\n"
        ),
        &format!(
            "VVRF drv 0 SIN(0 0.1 1Meg 0 0 0)\n\
             R9 drv eo 10k\n\
             {spice_loop}\
             .HB 1Meg HARMS=4 SOURCE1=VVRF\n\
             .STB DEC 20 10 100k PROBE=VIPRB0 FROM=HB LOOPGAIN=TRANSMISSION\n"
        ),
    );
    // Around a driven pss's steady state.
    assert_same_answers(
        "shooting-loop",
        &format!(
            "VRF (drv 0) vsource type=sine ampl=0.1 freq=1M\n\
             R9 (drv eo) resistor r=10k\n\
             {loop_body}\
             pss1 pss fund=1M\n\
             ps1 pstb start=10 stop=100k dec=20 probe=IPRB0\n"
        ),
        &format!(
            "VVRF drv 0 SIN(0 0.1 1Meg 0 0 0)\n\
             R9 drv eo 10k\n\
             {spice_loop}\
             .PSS FUND=1Meg\n\
             .STB DEC 20 10 100k PROBE=VIPRB0 FROM=PSS LOOPGAIN=TRANSMISSION\n"
        ),
    );
}

#[test]
fn a_spectre_pxf_reads_every_source_around_the_pss_before_it() {
    let mixer = "VLO (lo 0) vsource type=sine ampl=0.1 freq=1M sinedc=0.6\n\
                 VRF (in lo) vsource dc=0\n\
                 R1 (in a) resistor r=100\n\
                 D1 (a out) dm\n\
                 R2 (out 0) resistor r=1k\n\
                 C1 (out 0) capacitor c=100p\n\
                 model dm diode is=1e-14 cjo=1p\n";
    let spice_mixer = "VVLO lo 0 SIN(0.6 0.1 1Meg 0 0 0)\n\
                       VVRF in lo DC 0\n\
                       R1 in a 100\n\
                       D1 a out dm\n\
                       R2 out 0 1k\n\
                       C1 out 0 100p\n\
                       .model dm d(is=1e-14 cjo=1p)\n";
    assert_same_answers(
        "pumped-transfers",
        &format!(
            "{mixer}pss1 pss fund=1M\n\
             px1 (out 0) pxf start=100k stop=400k lin=3 maxsideband=2\n"
        ),
        &format!(
            "{spice_mixer}.PSS FUND=1Meg\n\
             .PXF LIN 4 100k 400k OUT=V(out) SOURCES=ALL MAXSIDEBAND=2 FROM=PSS\n"
        ),
    );
}

#[test]
fn spectre_periodic_s_parameters_answer_what_their_spice_cards_answer() {
    // A diode the LO pumps, between two 50 Ohm ports.
    let mixer = "VLO (lo 0) vsource type=sine ampl=0.3 freq=1M sinedc=0.6 fundname=\"flo\"\n\
                 R0 (lo a) resistor r=100\n\
                 D1 (a 0) dm\n\
                 R1 (p1 a) resistor r=50\n\
                 R2 (a p2) resistor r=50\n\
                 P1 (p1 0) port num=1\n\
                 P2 (p2 0) port num=2\n\
                 model dm diode is=1e-14 cjo=1p\n";
    let spice_mixer = "VVLO lo 0 SIN(0.6 0.3 1Meg 0 0 0)\n\
                       R0 lo a 100\n\
                       D1 a 0 dm\n\
                       R1 p1 a 50\n\
                       R2 a p2 50\n\
                       PP1 p1 0 PORT=1 Z0=50 DC 0\n\
                       PP2 p2 0 PORT=2 Z0=50 DC 0\n\
                       .model dm d(is=1e-14 cjo=1p)\n";
    assert_same_answers(
        "pumped-ports",
        &format!(
            "{mixer}pss1 pss fund=1M\n\
             psp1 psp start=10k stop=100k lin=3 ports=[P2 P1] portharmsvec=[0 0] \
             maxsideband=2 donoise=no\n"
        ),
        &format!("{spice_mixer}.PSS FUND=1Meg\n.PSP LIN 4 10k 100k PORTS=(2,1) MAXSIDEBAND=2\n"),
    );
    assert_same_answers(
        "balanced-ports",
        &format!(
            "{mixer}hb1 hb funds=[\"flo\"] maxharms=[8]\n\
             hsp1 hbsp start=10k stop=100k lin=3 maxsideband=2 portharmsvec=[0 0] \
             donoise=no\n"
        ),
        &format!(
            "{spice_mixer}.HB 1Meg HARMS=8 SOURCE1=VVLO\n\
             .HBSP LIN 4 10k 100k MAXSIDEBAND=2 FROM=HB\n"
        ),
    );
    // Each card binds the steady state it names and is refused without one.
    for (card, required) in [(".PSP", "a preceding .PSS"), (".HBSP", "a preceding .HB")] {
        let other = if card == ".PSP" {
            ".HB 1Meg"
        } else {
            ".PSS FUND=1Meg"
        };
        let error = rspice_core::execution::DeckPlan::from_netlist(
            &spice(
                "unbound",
                &format!("{spice_mixer}{other}\n{card} LIN 2 1k 2k\n"),
            ),
            &Default::default(),
        )
        .expect_err("the card names a steady state the deck lacks")
        .to_string();
        assert!(error.contains(card) && error.contains(required), "{error}");
    }
}

#[test]
fn a_port_puts_each_level_it_states_across_a_matched_load() {
    // 0.5 V across the matched load at the operating point.
    let netlist = spectre(
        "matched-dc",
        "P1 (in 0) port dc=0.5\n\
         R1 (in 0) resistor r=50\n",
    );
    let operating_point = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    let level = operating_point
        .try_voltage_named("in")
        .expect("in is a node");
    assert!((level - 0.5).abs() <= 1e-12, "V(in) = {level}");

    // And the periodic drive its pacmag= states, around a pss of its own
    // sine.
    let spectre_deck = "P1 (in 0) port type=sine ampl=0.1 freq=1M pacmag=0.5\n\
                        R1 (in 0) resistor r=50\n\
                        pss1 pss fund=1M\n\
                        pac1 pac start=10k stop=1M dec=3\n";
    assert_same_answers(
        "matched-pac",
        spectre_deck,
        "PP1 in 0 Z0=50 SIN(0 0.2 1Meg 0 0 0)\n\
         R1 in 0 50\n\
         .PSS FUND=1Meg\n\
         .PAC DEC 3 10k 1Meg INPUT=PP1 PACMAG=1 MAXSIDEBAND=7 FROM=PSS\n",
    );
    let netlist = spectre("matched-pac", spectre_deck);
    let engine = Engine::default();
    let mut carrier = None;
    for analysis in &netlist.analyses {
        match analysis {
            AnalysisCommand::Pss(card) => {
                carrier = Some(
                    engine
                        .run_pss_operating_point_with_abort(
                            &netlist,
                            PssConfig::from(card.as_ref()),
                            &NoAbort,
                        )
                        .expect("pss solves"),
                );
            }
            AnalysisCommand::Pac(card) => {
                let run = engine
                    .run_pac_from_pss_with_abort(
                        &netlist,
                        PacConfig::from(card.as_ref()),
                        carrier.as_ref().expect("a pss precedes the pac"),
                        &NoAbort,
                    )
                    .expect("periodic AC solves");
                let result = &run.result;
                let input = result
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("in"))
                    .expect("every node is reported");
                for (index, &frequency) in result.frequencies.iter().enumerate() {
                    let level = result
                        .get_sideband_data(index, 0)
                        .expect("sideband zero is reported")
                        .node_voltages[input];
                    assert!(
                        (level - Complex64::new(0.5, 0.0)).norm() <= 1e-6,
                        "at {frequency} Hz the matched load takes {level}, not pacmag=0.5"
                    );
                }
            }
            other => panic!("the deck holds no {other:?}"),
        }
    }
}

#[test]
fn spectre_quasi_periodic_analyses_answer_what_their_spice_cards_answer() {
    let circuit = "VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" pacmag=0.5\n\
                   VLO (lo 0) vsource type=sine ampl=0.2 freq=1.1M fundname=\"flo\"\n\
                   R1 (in out) resistor r=1k\n\
                   R2 (lo out) resistor r=1k\n\
                   C1 (out 0) capacitor c=1n\n";
    let spice_circuit = "VVRF in 0 SIN(0 0.1 1Meg 0 0 0)\n\
                         VVLO lo 0 SIN(0 0.2 1.1Meg 0 0 0)\n\
                         R1 in out 1k\n\
                         R2 lo out 1k\n\
                         C1 out 0 1n\n";
    assert_same_answers(
        "two-tone",
        &format!(
            "{circuit}\
             qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qa1 qpac start=10k stop=1M dec=3 clockmaxharm=2\n\
             qn1 (out 0) qpnoise start=10k stop=1M dec=3 clockmaxharm=2\n\
             qx1 (out 0) qpxf start=10k stop=1M dec=3 clockmaxharm=1 freqaxis=out\n"
        ),
        &format!(
            "{spice_circuit}\
             .QPSS 1Meg 1.1Meg HARMS=(3,2) HARMSTOL=1e-3\n\
             .QPAC DEC 3 10k 1Meg SOURCE=VVRF INLATTICE=(0,0) MINLATTICE=(-2,-2) \
             MAXLATTICE=(2,2) MAG=0.5 FROM=QPSS\n\
             .QPNOISE DEC 3 10k 1Meg OUT=V(out) OUTLATTICE=(0,0) MINLATTICE=(-2,-2) \
             MAXLATTICE=(2,2) FROM=QPSS\n\
             .QPXF DEC 3 10k 1Meg OUT=V(out) OUTLATTICE=(0,0) SOURCES=ALL MAXORDERS=(1,2) \
             FROM=QPSS\n"
        ),
    );
    // The large tone kept out to the widest clock harmonic its analyses
    // read, 7 when unsaid.
    assert_same_answers(
        "two-tone-default-clock",
        &format!(
            "{circuit}\
             qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qa1 qpac start=10k stop=1M dec=3\n"
        ),
        &format!(
            "{spice_circuit}\
             .QPSS 1Meg 1.1Meg HARMS=(7,2) HARMSTOL=1e-3\n\
             .QPAC DEC 3 10k 1Meg SOURCE=VVRF INLATTICE=(0,0) MAG=0.5 FROM=QPSS\n"
        ),
    );
    // The S-parameters of the ports a qpsp lists, in its order.
    assert_same_answers(
        "two-tone-ports",
        "VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\"\n\
         VLO (lo 0) vsource type=sine ampl=0.2 freq=1.1M fundname=\"flo\"\n\
         P1 (a 0) port num=1\n\
         P2 (b 0) port num=2\n\
         R1 (a b) resistor r=100\n\
         R2 (in a) resistor r=1k\n\
         R3 (lo b) resistor r=1k\n\
         qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[2 1]\n\
         qs1 qpsp start=10k stop=1M dec=3 donoise=no ports=[P2 P1] portharmsvec=[0 0 0 0]\n",
        "VVRF in 0 SIN(0 0.1 1Meg 0 0 0)\n\
         VVLO lo 0 SIN(0 0.2 1.1Meg 0 0 0)\n\
         PP1 a 0 PORT=1 Z0=50 DC 0\n\
         PP2 b 0 PORT=2 Z0=50 DC 0\n\
         R1 a b 100\n\
         R2 in a 1k\n\
         R3 lo b 1k\n\
         .QPSS 1Meg 1.1Meg HARMS=(2,1) HARMSTOL=1e-3\n\
         .QPSP DEC 3 10k 1Meg PORTS=(2,1) FROM=QPSS\n",
    );
}

/// A qpsp's noise figure reads its port 1 as the source, at the port's
/// 290 K, and leaves the load's noise out: a 50 Ohm series resistor between
/// 50 Ohm ports, beside two tones it does not mix, has the noise factor
/// 1 + T/290 K in a circuit at T.
#[test]
fn a_spectre_qpsp_refers_its_noise_figure_to_a_290_kelvin_input_port() {
    let netlist = spectre(
        "two-tone-noise",
        "VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\"\n\
         VLO (lo 0) vsource type=sine ampl=0.2 freq=1.1M fundname=\"flo\"\n\
         R2 (in 0) resistor r=1k\n\
         R3 (lo 0) resistor r=1k\n\
         P1 (a 0) port num=1\n\
         P2 (b 0) port num=2\n\
         R1 (a b) resistor r=50\n\
         qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[1 1]\n\
         qs1 qpsp start=10k stop=1M dec=1 ports=[P1 P2] portharmsvec=[0 0 0 0] \
         clockmaxharm=1\n",
    );
    let [AnalysisCommand::Qpss(qpss), AnalysisCommand::Qpsp(qpsp)] = netlist.analyses.as_slice()
    else {
        panic!("a .QPSS and a .QPSP: {:?}", netlist.analyses);
    };
    let kelvin = 300.0;
    let engine = Engine::new(SimulationConfig {
        temperature: kelvin,
        ..SimulationConfig::default()
    });
    let steady = engine
        .run_qpss_with_abort(
            &netlist,
            QpssConfig::from_qpss_card(qpss).expect("qpss configures"),
            &NoAbort,
        )
        .expect("qpss solves");
    let result = engine
        .run_qpsp_card_from_qpss_with_abort(&netlist, qpsp, &steady, &NoAbort)
        .expect("quasi-periodic S-parameters and noise solve");
    let parameters = result
        .noise_parameters
        .expect("the qpsp computes port noise");
    assert_eq!(parameters.len(), 3);
    let expected = 1.0 + kelvin / 290.0;
    for point in &parameters {
        assert!(
            (point.noise_factor - expected).abs() <= 1e-9 * expected,
            "F = {}, closed form {expected}",
            point.noise_factor
        );
    }
}
