//! Manual-card import and per-instance execution contracts, including configuration round trips.

use super::*;

use crate::sweeps::CornerBaseMode;
use rspice_simulation_contract::config::FrequencySweep;

#[test]
fn a_card_at_a_transient_state_is_refused_rather_than_queued_at_the_operating_point() {
    for (card, keyword) in [
        (".ac dec 10 1 1meg actimes=1u", "ACTIMES="),
        (
            ".noise v(out) v1 dec 10 1 1meg checkpoint=\"s.chk\"",
            "CHECKPOINT=",
        ),
    ] {
        let errors = build_manual_deck_queue(&format!(
            "state card\nV1 in 0 pulse(0 1 0 1n 1n 1 2) ac 1\nR1 in out 1k\nC1 out 0 1n\n\
                 .tran 10n 5u\n{card}\n.end\n"
        ))
        .expect_err("a typed queue cannot carry a transient state");
        assert!(
            errors.iter().any(|error| error.contains(keyword)),
            "{card}: {errors:?}"
        );
    }
}

/// A loop gain around a shooting steady state, as `.STB FROM=PSS` or as
/// `.PSTB`, queues the periodic loop gain the plan binds to the `.PSS`, with
/// the probe and band its card names, its card written back as it came.
#[test]
fn a_loop_gain_around_a_shooting_steady_state_queues_the_periodic_loop_gain() {
    for (card, head, tail) in [
        (
            ".stb dec 10 1k 100k probe=vprobe from=pss",
            ".stb ",
            " FROM=PSS",
        ),
        (".pstb dec 10 1k 100k probe=vprobe", ".pstb ", "NYQUIST=yes"),
    ] {
        let queue = build_manual_deck_queue(&format!(
            "pumped loop\nV1 in 0 SIN(0 0.1 1Meg)\nE1 eo 0 in ctrl -2\nVprobe eo x DC 0\n\
                 R1 x ctrl 1k\nC1 ctrl 0 1n\n.pss fund=1Meg\n{card}\n.end\n"
        ))
        .unwrap_or_else(|errors| panic!("{card}: {errors:?}"));
        let queued = queue
            .iter()
            .find(|queued| matches!(queued.spec, AnalysisSpec::Pstb { .. }))
            .unwrap_or_else(|| panic!("{card} queues the periodic loop gain: {queue:?}"));
        let AnalysisSpec::Pstb {
            probe_node,
            start_freq,
            stop_freq,
            ..
        } = &queued.spec
        else {
            unreachable!("found by its variant above");
        };
        assert!(probe_node.eq_ignore_ascii_case("vprobe"), "{probe_node}");
        assert_eq!((*start_freq, *stop_freq), (1.0e3, 1.0e5));
        assert!(
            queued.analysis_line.starts_with(head) && queued.analysis_line.ends_with(tail),
            "{card}: {}",
            queued.analysis_line
        );
    }
}

/// A periodic scattering card queues the request it states: its sweep,
/// window and tolerances, and the ports `PORTS=` lists, in its order, each
/// named by the plane and reference resistance the deck's own port element
/// gives it. A card that lists no ports reports every port.
#[test]
fn a_periodic_scattering_card_queues_the_request_it_states() {
    use rspice_simulation_contract::analysis_spec::SpPort;
    let deck = |card: &str| {
        format!(
            "ports\nV1 a 0 SIN(0 0.1 1Meg)\nR1 a b 50\nR2 b c 50\n\
             P1 b 0 PORT=1 Z0=50 DC 0\nP2 c 0 PORT=2 Z0=75 DC 0\n\
             .pss fund=1Meg\n.hb 1Meg\n{card}\n.end\n"
        )
    };
    let specs = specs_for(&deck(
        ".psp lin 2 1k 2k ports=(2,1) maxsideband=3 reltol=1e-4 abstol=1e-13",
    ));
    let Some(AnalysisSpec::Psp {
        start_freq,
        stop_freq,
        points_per_unit,
        sweep,
        ports,
        max_sideband,
        reltol,
        abstol,
        mixed_mode: false,
        noise_parameters: false,
        noise_reference: None,
    }) = specs
        .iter()
        .find(|spec| matches!(spec, AnalysisSpec::Psp { .. }))
    else {
        panic!("{specs:?}");
    };
    assert_eq!(
        (*start_freq, *stop_freq, *points_per_unit, *sweep),
        (1e3, 2e3, 2, FrequencySweep::Linear)
    );
    assert_eq!((*max_sideband, *reltol, *abstol), (3, 1e-4, 1e-13));
    let plane = |node: &str, z0| SpPort {
        node_pos: node.to_owned(),
        node_neg: "0".to_owned(),
        z0: Some(z0),
    };
    let planes = ports
        .iter()
        .map(|port| SpPort {
            node_pos: port.node_pos.to_ascii_lowercase(),
            ..port.clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(planes, [plane("c", 75.0), plane("b", 50.0)]);

    let specs = specs_for(&deck(".hbsp dec 3 1k 1Meg"));
    let Some(AnalysisSpec::Hbsp {
        ports,
        max_sideband,
        reltol,
        sweep,
        ..
    }) = specs
        .iter()
        .find(|spec| matches!(spec, AnalysisSpec::Hbsp { .. }))
    else {
        panic!("{specs:?}");
    };
    assert!(ports.is_empty(), "every port is reported: {ports:?}");
    assert_eq!(
        (*max_sideband, *reltol, *sweep),
        (5, 1e-3, FrequencySweep::Decade)
    );

    let errors = build_manual_deck_queue(&deck(".psp lin 2 1k 2k ports=(3)"))
        .expect_err("the deck declares no port 3");
    assert!(
        errors.iter().any(|error| error.contains(
            ".PSP PORTS= lists port 3, and the deck declares ports 1, 2; list ports it declares"
        )),
        "{errors:?}"
    );

    // Port noise: the noise waves, and the noise parameters between the
    // channels the card names, each termination at its own port's noise
    // temperature.
    let specs = specs_for(&deck(
        ".hbsp lin 2 1k 2k maxsideband=2 donoise=yes noisein=2 noiseout=1 noiseinsideband=1 \
         imagesideband=-1 tref=300 tunused=ports",
    ));
    let Some(AnalysisSpec::Hbsp {
        noise_parameters: true,
        noise_reference: Some(reference),
        ..
    }) = specs
        .iter()
        .find(|spec| matches!(spec, AnalysisSpec::Hbsp { .. }))
    else {
        panic!("{specs:?}");
    };
    assert_eq!(
        reference,
        &rspice_core::analysis::s_param::PeriodicPortNoiseReference {
            input_port: 2,
            output_port: 1,
            input_sideband: 1,
            output_sideband: 0,
            reference_temperature_kelvin: 300.0,
            termination_temperature_kelvin: 290.0,
            terminations_at_ports: true,
            image_sideband: Some(-1),
        }
    );
    let specs = specs_for(&deck(".psp lin 2 1k 2k donoise=yes"));
    assert!(
        specs.iter().any(|spec| matches!(
            spec,
            AnalysisSpec::Psp {
                noise_parameters: true,
                noise_reference: None,
                ..
            }
        )),
        "{specs:?}"
    );
    for (card, expected) in [
        (
            ".psp lin 2 1k 2k noisein=1 noiseout=2",
            ".PSP: noise parameters are derived from the noise correlations; set DONOISE=YES, or \
             remove NOISEIN= and NOISEOUT=",
        ),
        (
            ".hbsp lin 2 1k 2k maxsideband=1 donoise=yes noisein=1 noiseout=2 \
             noiseoutsideband=-2",
            ".HBSP: NOISEOUTSIDEBAND=-2 lies outside the sidebands MAXSIDEBAND=1 reads; give \
             MAXSIDEBAND=2 or more",
        ),
    ] {
        let errors = build_manual_deck_queue(&deck(card)).expect_err(card);
        assert!(
            errors.iter().any(|error| error.contains(expected)),
            "{card}: {errors:?}"
        );
    }
}

/// A `.QPSP` card queues the quasi-periodic request it states, its ports,
/// sidebands and noise settings included.
#[test]
fn a_quasi_periodic_scattering_card_queues_the_request_it_states() {
    let card = ".QPSP DEC 3 1k 1Meg PORTS=(2,1) LATTICES=((0,0),(1,-1)) DONOISE=YES NOISEIN=1 \
                NOISEOUT=2 TUNUSED=PORTS";
    let deck = format!(
        "qpsp\nP1 a 0 portnum=1 z0=50\nP2 b 0 portnum=2 z0=50\nR1 a b 50\n\
         V1 c1 0 SIN(0 1 1k)\nR2 c1 0 1k\nV2 c2 0 SIN(0 1 1.5k)\nR3 c2 0 1k\n\
         .qpss 1k 1.5k\n{card}\n.end\n"
    );
    let specs = specs_for(&deck);
    let spec = specs
        .iter()
        .find(|spec| matches!(spec, AnalysisSpec::Qpsp { .. }))
        .unwrap_or_else(|| panic!("{specs:?}"));
    let netlist = rspice_core::netlist::parse_netlist(&deck).unwrap();
    let Some(read) = netlist.analyses.iter().find_map(|analysis| match analysis {
        AnalysisCommand::Qpsp(card) => Some(card),
        _ => None,
    }) else {
        panic!("{:?}", netlist.analyses);
    };
    assert_eq!(
        rspice_core::engine::QpspRequest::from_qpsp_card(&spec.qpsp_card().unwrap()).unwrap(),
        rspice_core::engine::QpspRequest::from_qpsp_card(read).unwrap()
    );
}

#[test]
fn a_loop_transmission_is_refused_rather_than_reported_as_the_return_ratio() {
    let errors = build_manual_deck_queue(
        "loop\nE1 eo 0 0 ctrl 2\nVprobe eo x DC 0\nR1 x ctrl 1k\nC1 ctrl 0 1n\n\
         .stb dec 10 1k 100k probe=vprobe loopgain=transmission\n.end\n",
    )
    .expect_err("Simulate cannot report the loop transmission");
    assert!(
        errors.iter().any(|error| error.contains(
            ".STB LOOPGAIN=TRANSMISSION reports the loop gain with the opposite sign, which \
             Simulate cannot report; remove LOOPGAIN= to report the return ratio, whose margins \
             are the same, or run the deck from the command line"
        )),
        "{errors:?}"
    );
}

#[test]
fn studio_sp_card_retains_differential_ports_and_effective_impedances() {
    use rspice_simulation_contract::sp_config::{SpConfig, SpPortConfig};
    let config = SpConfig {
        z0: 75.0,
        ports: vec![
            SpPortConfig::single_ended(1, "in"),
            SpPortConfig {
                number: 2,
                node_pos: "out".into(),
                node_neg: "ref".into(),
                z0: Some(100.0),
            },
        ],
        do_noise: true,
        ..Default::default()
    };
    let specs = specs_for(&format!(
        "SP export\nR1 in out 100\nR2 ref 0 50\n{}\n.end\n",
        config.to_spice()
    ));
    let [
        AnalysisSpec::SParameter {
            ports, do_noise, ..
        },
    ] = specs.as_slice()
    else {
        panic!("{specs:?}");
    };
    assert_eq!(ports.len(), 2);
    assert_eq!(ports[0].z0, Some(75.0));
    assert_eq!(ports[1].z0, Some(100.0));
    assert!(ports[1].node_neg.eq_ignore_ascii_case("ref"));
    assert!(*do_noise);
}

#[test]
fn studio_stb_card_retains_disabled_nyquist() {
    let config = rspice_simulation_contract::stb_draft::StbConfig {
        compute_nyquist: false,
        ..Default::default()
    };
    let specs = specs_for(&format!(
        "STB export\nV1 in 0 1\nR1 in out 1k\nLSTB out load 1n\nR2 load 0 1k\n{}\n.end\n",
        config.to_spice()
    ));
    assert!(matches!(
        &specs[0],
        AnalysisSpec::Stb {
            compute_nyquist: false,
            ..
        }
    ));
}

#[test]
fn manual_fourier_retains_periods_and_explicit_window() {
    let specs = specs_for(
        "Fourier window\nV1 in 0 SIN(0 1 1k)\nR1 in 0 1k\n.tran 1u 10m\n.four 1k 5 V(in) PERIODS=3 FROM=2m TO=8m\n.end\n",
    );
    assert!(
        specs
            .iter()
            .any(|spec| matches!(spec, AnalysisSpec::Fourier {
            num_periods: 3, start_time, stop_time, ..
        } if *start_time == 0.002 && *stop_time == 0.008))
    );
}

fn specs_for(source: &str) -> Vec<AnalysisSpec> {
    build_manual_deck_queue(source)
        .expect("manual deck queue")
        .into_iter()
        .map(|q| q.spec)
        .collect()
}

/// A hand-written `.TRAN` card with noise keywords is a transient-noise
/// analysis, not an ordinary transient with a request quietly discarded.
///
/// The keywords land in the deck's options rather than on the command, so
/// nothing in the command this reader matches on says the run is noisy.
/// Before this arm existed the deck planned a plain transient, ran without
/// noise, and reported no difference — the run the author asked for was
/// simply not the run that happened.
#[test]
fn a_manual_deck_with_noisefmax_is_read_as_transient_noise() {
    let specs = specs_for(
        "noisy deck\n\
             V1 in 0 DC 1\n\
             R1 in out 10k\n\
             R2 out 0 10k\n\
             .tran 1n 1u 0 2n NOISEFMAX=5e8 NOISEFMIN=1k NOISESEED=97 NOISESCALE=0.5\n\
             .end\n",
    );
    let [
        AnalysisSpec::TransientNoise {
            stop_time,
            step_time,
            start_time,
            max_timestep,
            seed,
            noise_fmax,
            noise_fmin,
            scale,
            uic,
        },
    ] = specs.as_slice()
    else {
        panic!("a noisy .tran card plans one transient-noise analysis: {specs:?}");
    };
    assert_eq!(*stop_time, 1.0e-6);
    assert_eq!(*step_time, 1.0e-9);
    assert_eq!(*start_time, 0.0);
    assert_eq!(*max_timestep, Some(2.0e-9));
    assert_eq!(*seed, Some(97));
    assert_eq!(*noise_fmax, 5.0e8);
    assert_eq!(*noise_fmin, Some(1.0e3));
    assert_eq!(*scale, 0.5);
    assert!(!*uic);

    // The same deck without the keywords is still the ordinary transient
    // it always was, so this arm reads a request rather than reclassifying
    // every `.tran` card in the corpus.
    let plain = specs_for(
        "plain deck\n\
             V1 in 0 DC 1\n\
             R1 in out 10k\n\
             R2 out 0 10k\n\
             .tran 1n 1u\n\
             .end\n",
    );
    assert!(
        matches!(plain.as_slice(), [AnalysisSpec::Transient { .. }]),
        "{plain:?}"
    );
}

/// The card the Studio writes, read back by the reader a hand-written deck
/// goes through, is the specification it was written from.
///
/// Two routes reach one run: the typed plan, and a deck someone was handed.
/// They have to agree, or a deck exported from the Studio and re-opened is
/// a different analysis from the one that produced it — with the same name
/// on it. Every field is compared, because the fields that would go missing
/// silently are exactly the ones the card spells as optional keywords.
#[test]
fn the_studio_card_round_trips_through_the_manual_deck_reader() {
    for noise_fmin in [None, Some(1.0e3)] {
        for scale in [1.0, 0.5, 0.0] {
            let authored = AnalysisSpec::TransientNoise {
                stop_time: 1.0e-6,
                step_time: 1.0e-9,
                start_time: 2.0e-7,
                max_timestep: Some(2.5e-10),
                seed: Some(0),
                noise_fmax: 5.0e8,
                noise_fmin,
                scale,
                uic: false,
            };
            let card = crate::analysis_preparation::build_transient_noise_command(&authored)
                .expect("the plan writes its card");
            let specs = specs_for(&format!(
                "round trip\n\
                     V1 in 0 DC 1\n\
                     R1 in out 10k\n\
                     R2 out 0 10k\n\
                     {card}\n\
                     .end\n"
            ));
            assert_eq!(
                specs.as_slice(),
                &[authored],
                "the card `{card}` read back as something else"
            );
        }
    }
}

/// A deck someone wrote by hand, with its own table name and its own row
/// order, opens as the frequency-table analysis on exactly that axis.
///
/// The two halves that could go wrong independently: the card has to be
/// recognized as this kind rather than as a graded `.ac`, and the axis has
/// to come from the deck's table rather than from any default — including
/// when the table is not sorted, which is the author's choice to make and
/// not a list this reader may reorder.
#[test]
fn a_hand_written_ac_data_deck_is_read_as_the_frequency_table_analysis() {
    let specs = specs_for(
        "hand written ac data\n\
             I1 out 0 AC 1\n\
             R1 out 0 1k\n\
             .ac data=measured\n\
             .data measured\n\
             + FREQ\n\
             + 1k\n\
             + 100\n\
             + 10k\n\
             .enddata\n\
             .print ac V(out)\n\
             .end\n",
    );
    let [
        AnalysisSpec::AcData {
            table_name,
            frequencies,
            ..
        },
    ] = specs.as_slice()
    else {
        panic!("a hand-written `.ac data=` deck is one frequency-table analysis: {specs:?}");
    };
    assert!(table_name.eq_ignore_ascii_case("measured"));
    assert_eq!(frequencies.as_slice(), [1.0e3, 100.0, 1.0e4]);
}

/// The card the Studio writes for a stated axis, read back by the reader a
/// hand-written deck goes through, is the specification it came from.
#[test]
fn the_studio_ac_frequency_table_cards_round_trip_through_the_manual_deck_reader() {
    let authored = AnalysisSpec::AcData {
        table_name: rspice_simulation_contract::config::AC_FREQUENCY_TABLE.to_owned(),
        frequencies: vec![37.0, 74.0, 148.5],
        table_options: Default::default(),
    };
    let cards = crate::analysis_preparation::build_ac_data_command(&authored)
        .expect("the plan writes its card and its table");
    let specs = specs_for(&format!(
        "round trip\n\
             I1 out 0 AC 1\n\
             R1 out 0 1k\n\
             {cards}\n\
             .end\n"
    ));
    let [
        AnalysisSpec::AcData {
            table_name,
            frequencies,
            ..
        },
    ] = specs.as_slice()
    else {
        panic!("the cards `{cards}` read back as something else: {specs:?}");
    };
    let AnalysisSpec::AcData {
        table_name: authored_table,
        frequencies: authored_frequencies,
        ..
    } = &authored
    else {
        unreachable!("the fixture is a frequency-table specification");
    };
    // The axis round-trips exactly. The table name round-trips up to case:
    // the parser canonicalizes an identifier to upper case and the
    // engine's table lookup is case-insensitive, so both spellings name
    // the same table.
    assert_eq!(frequencies, authored_frequencies, "{cards}");
    assert!(
        table_name.eq_ignore_ascii_case(authored_table),
        "the cards `{cards}` came back naming '{table_name}'"
    );
}

/// A deck that says nothing about the seed carries the seed the engine
/// will actually play.
///
/// The reader cannot leave it unresolved: the specification's seed is what
/// the form shows and what the Studio's own card would write, so a plan
/// read from a silent deck has to name the realization that deck ran. The
/// value is proved rather than asserted — two runs, one silent about the
/// seed and one stating the resolved constant, must produce bit-identical
/// waveforms. That is what ties this crate's constant to the engine's
/// without exporting it.
#[test]
fn a_deck_without_a_noise_seed_carries_the_engine_resolved_default() {
    const SILENT: &str = "silent seed\n\
                              V1 in 0 DC 1\n\
                              R1 in out 10k\n\
                              R2 out 0 10k\n\
                              .tran 1n 1u NOISEFMAX=1e9\n\
                              .end\n";

    let specs = specs_for(SILENT);
    let [AnalysisSpec::TransientNoise { seed, .. }] = specs.as_slice() else {
        panic!("a silent-seed noisy card still plans transient noise: {specs:?}");
    };
    assert_eq!(*seed, Some(ENGINE_DEFAULT_NOISE_SEED));

    // The engine's own answer, measured: the same deck with this seed
    // stated must play the realization the silent deck played.
    let run = |deck: &str| -> Vec<u64> {
        let netlist = rspice_core::Netlist::parse(deck).expect("the deck parses");
        let result = rspice_core::Engine::new(rspice_core::SimulationConfig::default())
            .run_tran(&netlist, 1.0e-6, 1.0e-9)
            .expect("the noisy transient converges");
        let node = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("the divider's output node is solved");
        result.voltages[node].iter().map(|v| v.to_bits()).collect()
    };
    let stated = SILENT.replace(
        "NOISEFMAX=1e9",
        &format!("NOISEFMAX=1e9 NOISESEED={ENGINE_DEFAULT_NOISE_SEED}"),
    );
    assert_eq!(
        run(SILENT),
        run(&stated),
        "this crate's default seed is not the one the engine resolves"
    );
}

#[test]
fn manual_deck_preserves_common_analysis_order() {
    let specs =
        specs_for("deck\nR1 out 0 1k\nV1 out 0 1 AC 1\n.op\n.ac dec 20 1 1g\n.tran 1n 1u\n.end\n");

    assert!(matches!(specs[0], AnalysisSpec::DcOp { .. }));
    assert!(matches!(
        specs[1],
        AnalysisSpec::Ac {
            start_freq,
            stop_freq,
            points_per_unit: 20,
            sweep: FrequencySweep::Decade
        } if (start_freq - 1.0).abs() < 1e-12 && (stop_freq - 1e9).abs() < 1.0
    ));
    assert!(matches!(
        specs[2],
        AnalysisSpec::Transient {
            step_time,
            stop_time,
            start_time,
            max_timestep: None,
            uic: false
        } if (step_time - 1e-9).abs() < 1e-21
            && (stop_time - 1e-6).abs() < 1e-18
            && start_time == 0.0
    ));
}

#[test]
fn manual_periodic_deck_owns_implicit_seed_and_typed_analysis_options() {
    let queue = build_manual_deck_queue(
            "periodic\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n.pss fund=1Meg points=128 harms=8\n.pac dec 20 1k 100Meg input=V1 out=out maxsideband=4\n.pnoise dec 10 1 1Meg out=out\n.end\n",
        )
        .expect("manual periodic queue");

    assert_eq!(queue.len(), 5);
    assert!(matches!(queue[0].spec, AnalysisSpec::DcOp { .. }));
    assert_eq!(queue[0].analysis_line, ".op (implicit PSS seed)");
    assert!(matches!(queue[1].spec, AnalysisSpec::Pss { .. }));
    assert!(matches!(
        queue[2].spec,
        AnalysisSpec::PssSpectrum { num_harmonics: 8 }
    ));
    assert!(queue[3].spec_options.pac.is_some());
    assert!(queue[4].spec_options.pnoise.is_some());
}

#[test]
fn manual_fourier_inherits_the_exact_transient_window() {
    let specs = specs_for(
        "Fourier deck\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.four 1k V(out)\n.tran 10u 5m 1m\n.end\n",
    );

    assert!(matches!(
        specs[0],
        AnalysisSpec::Fourier {
            start_time,
            stop_time,
            ..
        } if (start_time - 1.0e-3).abs() < 1.0e-15
            && (stop_time - 5.0e-3).abs() < 1.0e-15
    ));
}

#[test]
fn manual_fourier_preserves_each_voltage_output_and_reference() {
    let specs = specs_for(
        "Fourier deck\nV1 in 0 SIN(0 1 1k)\nR1 in out 1k\nR2 out 0 1k\n.four 1k V(out) V(out,in)\n.tran 10u 5m\n.end\n",
    );

    assert_eq!(specs.len(), 3);
    assert!(matches!(
        &specs[0],
        AnalysisSpec::Fourier {
            output_node,
            output_ref,
            ..
        } if output_node.eq_ignore_ascii_case("out")
            && (output_ref == "0" || output_ref.eq_ignore_ascii_case("gnd"))
    ));
    assert!(matches!(
        &specs[1],
        AnalysisSpec::Fourier {
            output_node,
            output_ref,
            ..
        } if output_node.eq_ignore_ascii_case("out")
            && output_ref.eq_ignore_ascii_case("in")
    ));
}

#[test]
fn manual_fourier_preserves_a_branch_current_output() {
    let specs = specs_for(
        "Fourier current deck\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.four 1k I(V1)\n.tran 10u 5m\n.end\n",
    );

    assert!(matches!(
        &specs[0],
        AnalysisSpec::Fourier {
            output_node,
            output_ref,
            ..
        } if output_node.eq_ignore_ascii_case("I(V1)") && output_ref.is_empty()
    ));
}

#[test]
fn manual_fourier_preserves_an_explicit_harmonic_count() {
    let specs = specs_for(
        "Fourier harmonic count\nV1 out 0 SIN(0 1 60)\nR1 out 0 1k\n.four 60 15 I(V1)\n.tran 100u 50m\n.end\n",
    );

    assert!(matches!(
        &specs[0],
        AnalysisSpec::Fourier {
            num_harmonics: 15,

            num_periods: 1,
            output_node,
            ..
        } if output_node.eq_ignore_ascii_case("I(V1)")
    ));
}

#[test]
fn manual_fourier_current_output_fails_closed_before_transient_when_unavailable() {
    let semiconductor = build_manual_deck_queue(
            "Fourier diode current\nV1 in 0 SIN(0 1 1k)\nD1 in 0 DMOD\n.model DMOD D\n.four 1k I(D1)\n.tran 10u 5m\n.end\n",
        )
        .expect_err("an unavailable semiconductor terminal current must fail preflight");
    assert!(
        semiconductor
            .join("; ")
            .contains("typed terminal-current selector"),
        "{semiconductor:?}"
    );

    let missing = build_manual_deck_queue(
        "Fourier missing current\nV1 in 0 SIN(0 1 1k)\n.four 1k I(R404)\n.tran 10u 5m\n.end\n",
    )
    .expect_err("a missing branch identity must fail preflight");
    assert!(missing.join("; ").contains("does not name a top-level"));
}

#[test]
fn manual_fourier_rejects_missing_or_ambiguous_transient_producers() {
    let missing = build_manual_deck_queue(
        "Fourier deck\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.four 1k V(out)\n.end\n",
    )
    .expect_err(".FOUR without .TRAN must fail closed");
    assert!(missing.join("; ").contains("exactly one .TRAN"));

    let ambiguous = build_manual_deck_queue(
            "Fourier deck\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.tran 10u 1m\n.tran 20u 2m\n.four 1k V(out)\n.end\n",
        )
        .expect_err(".FOUR with multiple .TRAN producers must fail closed");
    assert!(ambiguous.join("; ").contains("found 2"));
}

#[test]
fn manual_deck_maps_hbint_order_to_exact_collocation_grid() {
    let specs = specs_for(
        "HB deck\nV1 in 0 PULSE(0 1 0 1n 1n 4n 10n)\nR1 in 0 1k\n.hb 100meg\n.options hbint numfreq=12\n.end\n",
    );

    assert!(matches!(
        &specs[0],
        AnalysisSpec::HarmonicBalance {
            tones,
            collocation_points: Some(25),
            ..
        } if tones.len() == 1
            && tones[0].harmonics == 12
            && (tones[0].frequency - 100.0e6).abs() < 1.0
    ));
}

#[test]
fn manual_deck_ac_data_uses_table_frequencies() {
    let queue = build_manual_deck_queue(
        "deck\n\
             I1 out 0 AC 1\n\
             R1 out 0 1k\n\
             .ac data=pts\n\
             .data pts\n\
             + FREQ\n\
             + 10\n\
             + 1\n\
             + 2.5\n\
             .enddata\n\
             .end\n",
    )
    .expect("manual AC DATA deck should queue");

    assert_eq!(queue.len(), 1);
    assert!(queue[0].config.is_none());
    assert!(queue[0].analysis_line.eq_ignore_ascii_case(".ac data=pts"));
    let AnalysisSpec::AcData {
        table_name,
        frequencies,
        ..
    } = &queue[0].spec
    else {
        panic!("expected AC DATA analysis");
    };
    assert!(table_name.eq_ignore_ascii_case("pts"));
    assert_eq!(frequencies.as_slice(), [10.0, 1.0, 2.5]);
}

#[test]
fn manual_deck_ac_data_requires_freq_column() {
    let err = build_manual_deck_queue(
        "deck\n\
             I1 out 0 AC 1\n\
             R1 out 0 1k\n\
             .ac data=pts\n\
             .data pts\n\
             + TEMP\n\
             + 25\n\
             .enddata\n\
             .end\n",
    )
    .expect_err("AC DATA table without FREQ should be rejected");

    assert!(
        err.iter().any(|message| message.contains("FREQ")),
        "expected FREQ diagnostic, got {err:?}"
    );
}

#[test]
fn manual_deck_sp_uses_rf_port_annotations() {
    let specs = specs_for(
        "deck\n\
             V2 out 0 dc 0 ac 1 portnum 2 z0 75\n\
             V1 in 0 dc 0 ac 1 portnum 1 z0 50\n\
             R1 in out 100\n\
             .sp lin 3 1Meg 3Meg\n\
             .end\n",
    );

    let AnalysisSpec::SParameter {
        start_freq,
        stop_freq,
        points_per_unit,
        sweep,
        z0,
        ports,
        do_noise,
    } = &specs[0]
    else {
        panic!("expected S-parameter analysis");
    };

    assert_eq!(*points_per_unit, 3);
    assert_eq!(*sweep, FrequencySweep::Linear);
    assert!((*start_freq - 1.0e6).abs() < 1e-6);
    assert!((*stop_freq - 3.0e6).abs() < 1e-6);
    assert_eq!(*z0, 50.0);
    assert!(ports.is_empty(), "authored ports resolve during execution");
    assert!(!do_noise);
    assert!(specs[0].validate().is_ok());
    let hierarchical = specs_for(
        "deck\n.subckt generator a b params: reference=75\nP1 a b portnum=1 z0={reference}\n.ends generator\nX1 p 0 generator\nR1 p 0 100\n.sp lin 3 1Meg 3Meg\n.end\n",
    );
    assert!(matches!(&hierarchical[0], AnalysisSpec::SParameter { ports, .. } if ports.is_empty()));
    assert!(hierarchical[0].validate().is_ok());
    let noisy = specs_for("deck\nP1 p 0 portnum=1\nR1 p 0 100\n.sp lin 3 1Meg 3Meg 1\n.end\n");
    assert!(matches!(
        noisy[0],
        AnalysisSpec::SParameter { do_noise: true, .. }
    ));
}

#[test]
fn temp_command_queue_fallback_reports_error_without_panicking() {
    let netlist = Netlist::default();
    let err = command_to_queue_item(
        &netlist,
        &AnalysisCommand::Temp {
            temperatures: vec![25.0],
        },
    )
    .expect_err(".temp fallback should be a recoverable queueing error");

    assert!(err.contains(".temp"));
    assert!(err.contains("temperature sweeps"));
}

#[test]
fn manual_deck_dc_and_noise_build_configs_without_dialog_state() {
    let queue = build_manual_deck_queue(
        "deck\nV1 in 0 0 AC 1\nR1 in out 1k\n.ac lin 5 1 5\n.noise v(out) V1 dec 10 1 1e6\n.end\n",
    )
    .expect("queue builds");

    assert!(matches!(queue[0].spec, AnalysisSpec::Ac { .. }));
    assert!(matches!(queue[1].config, Some(AnalysisConfig::Noise(_))));
}

#[test]
fn manual_deck_mc_and_step_are_runnable_specs() {
    let queue = build_manual_deck_queue(
            "deck\n.param rload=1k\nV1 in 0 1\nR1 in out {rload}\nR2 out 0 1k\n.step param rload 500 1500 500\n.mc 8 seed 7 dist uniform spread 0.05\n.end\n",
        )
        .expect("manual deck queue");

    // The study runs at each point, as `rspice run` solves the whole deck there.
    assert_eq!(queue.len(), 3);
    for (index, task) in queue.iter().enumerate() {
        assert!(matches!(task.spec, AnalysisSpec::MonteCarlo { .. }));
        assert!(task.config.is_none());
        assert_eq!(
            task.spec_options.member,
            Some(FamilyMember::StepPoint { index })
        );
    }
}

#[test]
fn manual_deck_tf_builds_classic_dc_transfer_spec() {
    let queue = build_manual_deck_queue(
        "deck\nV1 in 0 DC 1\nR1 in out 1k\nR2 out 0 1k\n.tf V(out) V1\n.end\n",
    )
    .expect("classic .tf should produce a runnable typed analysis");

    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].analysis_line, ".tf");
    assert!(queue[0].config.is_none());
    assert!(matches!(
        &queue[0].spec,
        AnalysisSpec::Tf {
            input_source,
            output_expression,
            transfer_gain: true,
            input_resistance: true,
            output_resistance: true,
            normalization: rspice_simulation_contract::analysis_spec::TfNormalization::None,
            accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy::Balanced,
            sweep: None,
        } if input_source == "V1" && output_expression == "V(OUT)"
    ));
}

#[test]
fn manual_deck_tf_preserves_differential_voltage_probe() {
    let queue = build_manual_deck_queue(
        "deck\nV1 in 0 DC 1\nR1 in out 1k\nR2 out ref 1k\nR3 ref 0 1k\n.tf V(out,ref) V1\n.end\n",
    )
    .expect("differential .tf should produce a runnable typed analysis");

    assert!(matches!(
        &queue[0].spec,
        AnalysisSpec::Tf {
            input_source,
            output_expression,
            ..
        } if input_source == "V1" && output_expression == "V(OUT,REF)"
    ));
}

#[test]
fn manual_deck_tf_preserves_branch_current_probe() {
    let queue = build_manual_deck_queue(
            "deck\nV1 in 0 DC 1\nR1 in mid 1k\nVMEAS mid out DC 0\nR2 out 0 1k\n.tf I(VMEAS) V1\n.end\n",
        )
        .expect("branch-current .tf should produce a runnable typed analysis");

    assert!(matches!(
        &queue[0].spec,
        AnalysisSpec::Tf {
            input_source,
            output_expression,
            ..
        } if input_source == "V1" && output_expression == "I(VMEAS)"
    ));
}

/// Two steps have no one axis to keep a value along, so the operating point
/// is solved whole at each point of their cross product.
#[test]
fn nested_steps_solve_the_operating_point_at_each_point() {
    let queue = build_manual_deck_queue(
            "deck\n.param rload=1k cload=1p\nV1 out 0 1\nR1 out 0 {rload}\nC1 out 0 {cload}\n.step param rload 1k 2k 1k\n.step param cload 1p 2p 1p\n.end\n",
        )
        .expect("nested steps are planned");

    assert_eq!(queue.len(), 4);
    for (index, task) in queue.iter().enumerate() {
        assert!(matches!(
            task.spec,
            AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. }
        ));
        assert_eq!(
            task.spec_options.member,
            Some(FamilyMember::StepPoint { index })
        );
    }
}

/// One `.TEMP` value is the temperature of the whole deck, so the deck's
/// analyses are queued as they stand.
#[test]
fn one_temperature_steps_nothing() {
    for cards in [
        ".temp 85\n.op\n.tran 10u 1m",
        ".noise V(out) V1 dec 10 1 1meg\n.temp 85",
        ".temp 85\n.mc 8 seed 7 dist uniform spread 0.05",
    ] {
        let deck = "deck\n.param r=1k\nV1 in 0 DC 1 AC 1\nR1 in out {r}\nC1 out 0 1n\n";
        let queue = build_manual_deck_queue(&format!("{deck}{cards}\n.end\n"))
            .unwrap_or_else(|error| panic!("{cards}: {error:?}"));
        assert_eq!(queue.len(), cards.lines().count() - 1, "{cards}");
        for task in &queue {
            assert!(!matches!(task.spec, AnalysisSpec::Parametric), "{cards}");
            assert!(task.spec_options.is_empty(), "{cards}");
        }
    }
}

/// Every analysis of a stepped deck runs at each point, and one read off
/// another reads that of its own point.
#[test]
fn every_analysis_of_a_stepped_deck_runs_at_each_point() {
    let circuit =
        "deck\n.param r=1k\nV1 in 0 DC 1 AC 1 SIN(0 1 1meg)\nR1 in out {r}\nC1 out 0 1n\n";
    for steps in [".step param r list 1k 2k 3k", ".temp 0 27 85"] {
        let deck = format!(
            "{circuit}{steps}\n.op\n.dc V1 0 1 0.5\n.ac dec 10 1 1meg\n.noise V(out) V1 dec 10 1 1meg\n\
             .tf V(out) V1\n.sens V(out)\n.pz in 0 out 0 vol pz\n.tran 10n 4u\n.four 1meg V(out)\n\
             .fft V(out) np=64\n.end\n"
        );
        let queue = build_manual_deck_queue(&deck).unwrap_or_else(|error| panic!("{error:?}"));
        // The operating point alone keeps one value per point.
        assert!(matches!(queue[0].spec, AnalysisSpec::Parametric), "{steps}");
        assert_eq!(queue.len(), 1 + 9 * 3, "{steps}: {queue:?}");
        let tasks = crate::execution::prepare_manual_tasks(
            rspice_vocabulary::product::ContentDigest::from_bytes([7; 32]),
            rspice_vocabulary::product::ObjectRevision::INITIAL,
            queue,
        )
        .expect("the deck's tasks are prepared");
        let member =
            |task: &crate::execution::PreparedTask| task.queued_analysis().spec_options.member;
        let mut readers = 0;
        for task in &tasks {
            for producer in task.dependencies() {
                let producer = tasks
                    .iter()
                    .find(|task| task.instance_id() == *producer)
                    .expect("its producer is a task of the run");
                assert_eq!(member(task), member(producer), "{steps}");
                readers += 1;
            }
        }
        assert_eq!(readers, 6, "a Fourier and an FFT at each point");
    }
}

/// Two cards of a deck that ask for one analysis are told apart by a number,
/// which each keeps at every point of a sweep; a card alone keeps its
/// analysis' own name at every point.
#[test]
fn two_cards_of_one_analysis_are_numbered_and_points_of_one_are_not() {
    let circuit = "loops\n.param r=1k\nE1 eo 0 0 ctrl 2\nVprobe eo x DC 0\nR1 x ctrl {r}\n\
                   C1 ctrl 0 1n\n";
    let light = ".stb dec 10 1k 100k probe=vprobe\n";
    let heavy = ".stb dec 10 1k 10k probe=vprobe\n";
    let names = |cards: &str| {
        let queue = build_manual_deck_queue(&format!("{circuit}{cards}.end\n"))
            .unwrap_or_else(|error| panic!("{error:?}"));
        crate::execution::prepare_manual_tasks(
            rspice_vocabulary::product::ContentDigest::from_bytes([7; 32]),
            rspice_vocabulary::product::ObjectRevision::INITIAL,
            queue,
        )
        .expect("the deck's tasks are prepared")
        .iter()
        .map(|task| {
            let point = match task.queued_analysis().spec_options.member {
                Some(FamilyMember::StepPoint { index }) => Some(index),
                _ => None,
            };
            (task.label().to_owned(), point)
        })
        .collect::<Vec<_>>()
    };
    let named = |name: &str, point| (name.to_owned(), point);

    assert_eq!(
        names(&format!("{light}{heavy}")),
        [named("STB 1", None), named("STB 2", None)]
    );
    let step = ".step param r list 1k 2k 3k\n";
    assert_eq!(
        names(&format!("{step}{light}")),
        [0, 1, 2].map(|point| named("STB", Some(point)))
    );
    let mut both = names(&format!("{step}{light}{heavy}"));
    both.sort();
    assert_eq!(
        both,
        [0, 1, 2, 3, 4, 5].map(|task| {
            let name = if task < 3 { "STB 1" } else { "STB 2" };
            named(name, Some(task % 3))
        })
    );
}

#[test]
fn manual_deck_rejects_multiple_monte_carlo_commands() {
    let err = build_manual_deck_queue(
        "deck\n.param rload=1k\nV1 out 0 1\nR1 out 0 {rload}\n.mc 4 seed 1\n.mc 5 seed 2\n.end\n",
    )
    .expect_err("multiple Monte Carlo commands should be diagnosed");

    assert!(
        err.iter().any(|message| message.contains("one .mc")),
        "expected duplicate .mc diagnostic, got {err:?}"
    );
}

#[test]
fn manual_deck_step_temp_of_a_transient_runs_one_transient_per_temperature() {
    let queue = build_manual_deck_queue(
            "deck\nV1 out 0 pulse(0 1 0 1n 1n 5n 10n)\nR1 out 0 1k\n.tran 1n 10n\n.step temp list 0 25 125\n.end\n",
        )
        .expect("manual deck queue");

    assert_eq!(queue.len(), 3, "{queue:?}");
    for (index, task) in queue.iter().enumerate() {
        assert!(
            matches!(task.spec, AnalysisSpec::Transient { stop_time, .. } if stop_time == 10e-9)
        );
        assert_eq!(
            task.spec_options.member,
            Some(FamilyMember::StepPoint { index })
        );
        assert!(task.spec_options.temp.is_none());
    }
}

#[test]
fn manual_deck_temp_list_uses_paired_op_base_analysis() {
    let queue = build_manual_deck_queue("deck\n.temp 25 125\nV1 out 0 1\n.op\n.end\n")
        .expect("manual deck queue");

    assert_eq!(queue.len(), 1);
    assert!(matches!(queue[0].spec, AnalysisSpec::Parametric));
    let temp = queue[0]
        .spec_options
        .temp
        .as_ref()
        .expect("temperature options");
    assert_eq!(temp.temperatures_c, vec![25.0, 125.0]);
    assert!(matches!(temp.base_mode, CornerBaseMode::Op));
}

#[test]
fn manual_deck_parameter_step_of_a_transient_runs_one_transient_per_point() {
    let queue = build_manual_deck_queue(
            "deck\n.param rload=1k\nV1 out 0 pulse(0 1 0 1n 1n 5n 10n)\nR1 out 0 {rload}\n.tran 1n 10n\n.step param rload 1k 2k 1k\n.end\n",
        )
        .expect("parameter step with transient should be planned");

    assert_eq!(queue.len(), 2, "{queue:?}");
    for (index, task) in queue.iter().enumerate() {
        assert!(matches!(task.spec, AnalysisSpec::Transient { .. }));
        assert_eq!(
            task.spec_options.member,
            Some(FamilyMember::StepPoint { index })
        );
        assert!(task.spec_options.parametric_base.is_none());
    }
}

#[test]
fn manual_deck_step_of_a_swept_analysis_runs_one_analysis_per_point() {
    let deck = |cards: &str| {
        format!(
            "deck\n.param r=1k c=1n\nV1 in 0 DC 1 AC 1\nR1 in out {{r}}\nC1 out 0 {{c}}\n{cards}\n.end\n"
        )
    };
    for (cards, points) in [
        (".step param r list 1k 2k 3k\n.dc V1 0 1 0.5", 3),
        (".step param c list 1n 10n\n.ac dec 10 1 1meg", 2),
        (
            ".noise V(out) V1 dec 10 1 1meg\n.step temp list -40 27 125",
            3,
        ),
        // Nested cards are the cross product of their points.
        (
            ".step param r list 1k 2k\n.step param c list 1n 10n 100n\n.step temp list 0 50\n.ac dec 10 1 1meg",
            12,
        ),
        (".step param r list 1k 2k\n.dc V1 0 1 0.5\n.temp 0 50", 4),
    ] {
        let queue = build_manual_deck_queue(&deck(cards))
            .unwrap_or_else(|error| panic!("{cards}: {error:?}"));
        assert_eq!(queue.len(), points, "{cards}: {queue:?}");
        for (index, task) in queue.iter().enumerate() {
            assert!(
                matches!(
                    task.spec,
                    AnalysisSpec::DcSweep { .. }
                        | AnalysisSpec::Ac { .. }
                        | AnalysisSpec::Noise { .. }
                ),
                "{cards}: {:?}",
                task.spec
            );
            assert_eq!(
                task.spec_options.member,
                Some(FamilyMember::StepPoint { index })
            );
            assert!(
                task.spec_options.temp.is_none() && task.spec_options.parametric_base.is_none()
            );
        }
    }

    // A stepped operating point stays one value per point.
    let op = build_manual_deck_queue(&deck(".step param r list 1k 2k\n.op"))
        .expect("stepped operating point");
    assert!(matches!(
        op[..],
        [QueuedAnalysis {
            spec: AnalysisSpec::Parametric,
            spec_options: SpecExecutionOptions {
                parametric_base: Some(CornerBaseMode::Op),
                member: None,
                ..
            },
            ..
        }]
    ));
}

#[test]
fn manual_deck_monte_carlo_of_a_transient_runs_one_transient_per_trial() {
    use crate::execution_options::FamilyMember;
    let deck = "deck\n.param r={agauss(1k,100,1)}\nV1 out 0 pulse(0 1 0 1n 1n 5n 10n)\nR1 out 0 {r}\n.op\n.mc 3 seed 9\n.tran 1n 10n\n.end\n";
    let queue = build_manual_deck_queue(deck).expect("Monte Carlo transient is planned");
    // The operating point runs as it stands; the study varies the transient.
    assert!(matches!(
        queue[0].spec,
        AnalysisSpec::DcOp { .. } | AnalysisSpec::LegacyDcOp
    ));
    let trials: Vec<_> = queue[1..]
        .iter()
        .map(|task| {
            assert!(matches!(task.spec, AnalysisSpec::Transient { .. }));
            task.spec_options.member
        })
        .collect();
    assert_eq!(
        trials,
        (0..3)
            .map(|index| Some(FamilyMember::MonteCarloTrial {
                index,
                redraws_functions: true,
                varies_parameters: false,
            }))
            .collect::<Vec<_>>()
    );

    // Without a .tran the card keeps its operating-point study.
    let study = build_manual_deck_queue(
        "deck\n.param r={agauss(1k,100,1)}\nV1 out 0 1\nR1 out 0 {r}\n.mc 3 seed 9\n.end\n",
    )
    .expect("operating-point study");
    assert!(matches!(
        study[..],
        [QueuedAnalysis {
            spec: AnalysisSpec::MonteCarlo { .. },
            ..
        }]
    ));
}

#[test]
fn manual_deck_transient_family_refusals_name_the_conflict() {
    let refused = |deck: &str| {
        build_manual_deck_queue(deck)
            .expect_err("refused")
            .join("\n")
    };
    let both = refused(
        "deck\n.param r={agauss(1k,100,1)}\nV1 out 0 1\nR1 out 0 {r}\n.mc 3\n.step param r list 1k 2k\n.tran 1n 10n\n.end\n",
    );
    assert!(
        both.contains("both a Monte Carlo study (.mc) and a .step or .temp sweep"),
        "{both}"
    );
    let nominal =
        refused("deck\n.param r=1k\nV1 out 0 1\nR1 out 0 {r}\n.mc 3\n.tran 1n 10n\n.end\n");
    assert!(
        nominal.contains("the .mc card has nothing to vary"),
        "{nominal}"
    );
}

/// A spectrum of a studied transient is read off each trial's own.
#[test]
fn a_fourier_of_a_studied_transient_runs_per_trial() {
    let queue = build_manual_deck_queue(
        "deck\n.param r={agauss(1k,100,1)}\nV1 out 0 SIN(0 1 1meg)\nR1 out 0 {r}\n.op\n.mc 3\n.tran 1n 10u\n.four 1meg V(out)\n.end\n",
    )
    .expect("the study is planned");
    let trials = queue
        .iter()
        .filter(|task| task.spec_options.member.is_some())
        .count();
    assert_eq!((queue.len(), trials), (7, 6), "{queue:?}");
}

#[test]
fn manual_deck_temp_only_reports_no_runnable_analysis() {
    let err = build_manual_deck_queue("deck\n.temp 25 125\n.end\n")
        .expect_err("temperature directive alone should not run");

    assert_eq!(err, ["the deck has no analysis, such as .op, .ac or .tran"]);
}

#[test]
fn manual_deck_adds_end_only_when_missing() {
    assert_eq!(compose_manual_deck_source("deck\n.op"), "deck\n.op\n.end\n");
    assert_eq!(compose_manual_deck_source(".end\n.op"), ".end\n.op\n.end\n");
    for terminal in [".end; done", ".END // done", ".end $ done", ".end   "] {
        let source = format!("deck\r\n.op\r\n{terminal}\r\n");
        assert_eq!(compose_manual_deck_source(&source), source);
    }
}

/// Spectre has no `.end` card and refuses SPICE's, so a deck that ends in
/// Spectre is given its `.end` after a return to SPICE, and a deck that
/// returned to SPICE itself is given the card alone.
#[test]
fn a_deck_that_ends_in_spectre_gets_its_end_card_in_spice() {
    let spectre = "R1 (a 0) resistor r=1k\n";
    for source in [
        format!("simulator lang=spectre\n{spectre}"),
        format!("title\nsimulator lang=spectre\n{spectre}"),
    ] {
        assert_eq!(
            compose_manual_deck_source(&source),
            format!("{source}simulator lang=spice\n.end\n")
        );
    }
    let back = format!("simulator lang=spectre\n{spectre}simulator lang=spice\n.op");
    assert_eq!(compose_manual_deck_source(&back), format!("{back}\n.end\n"));
}

#[test]
fn manual_deck_reports_no_analysis() {
    let err =
        build_manual_deck_queue("deck\nR1 a 0 1k\n.end\n").expect_err("no analysis should fail");
    assert_eq!(err, ["the deck has no analysis, such as .op, .ac or .tran"]);
}

/// A hand-written `.SENS` card reaches the run with its own filter and
/// its own band.
///
/// Before this, the reader dropped the filter list and kept only the
/// band's lower edge: a deck that asked for four variables across sixty
/// frequencies ran every variable at one. That is the defect being fixed,
/// and a bare card now means what the engine means by it.
#[test]
fn a_hand_written_sens_card_keeps_its_filter_and_its_sweep() {
    use rspice_simulation_contract::config::FrequencySweep;

    let deck =
        |card: &str| format!("sens deck\nV1 in 0 AC 1\nR1 in out 1k\nC1 out 0 1n\n{card}\n.end\n");
    let spec_for = |card: &str| {
        specs_for(&deck(card))
            .into_iter()
            .next()
            .expect("one .sens card is one analysis")
    };

    // A bare card: the engine's own default set, and no band.
    let AnalysisSpec::Sensitivity {
        filter,
        sweep,
        ac_mode,
        frequency,
        ..
    } = spec_for(".sens V(out)")
    else {
        panic!("a .sens card is a sensitivity analysis");
    };
    assert_eq!(filter, "");
    assert_eq!(sweep, None);
    assert!(!ac_mode);
    assert_eq!(frequency, None);

    let AnalysisSpec::Sensitivity { filter, sweep, .. } =
        spec_for(".sens V(out) R1 PARAM:* AC DEC 1 1k 1k")
    else {
        panic!("a .sens card is a sensitivity analysis");
    };
    assert_eq!(filter, "R1 PARAM:*");
    assert_eq!(sweep, None, "DEC 1 f f is the one-frequency card");

    let AnalysisSpec::Sensitivity {
        filter,
        sweep,
        frequency,
        ..
    } = spec_for(".sens V(out) C* AC OCT 5 10 1Meg")
    else {
        panic!("a .sens card is a sensitivity analysis");
    };
    assert_eq!(filter, "C*");
    assert_eq!(frequency, Some(10.0));
    let sweep = sweep.expect("an authored band reaches the spec");
    assert_eq!(sweep.stop_frequency, 1.0e6);
    assert_eq!(sweep.points, 5);
    assert_eq!(
        rspice_simulation_contract::config::SensitivitySweep::from_spec(sweep).variation,
        FrequencySweep::Octave
    );
}

/// The single-frequency card and the band are told apart by exactly what
/// the form writes for one, not by a count alone.
#[test]
fn a_bare_hand_written_sens_card_means_what_the_engine_means() {
    use rspice_core::netlist::{FreqVariation, SensitivityAcSweep};

    assert_eq!(
        sensitivity_sweep_from_card(&SensitivityAcSweep {
            variation: FreqVariation::Dec,
            points: 1,
            start_freq: 1.0e3,
            stop_freq: 1.0e3,
        }),
        None
    );
    // One point over a real band is a band, and so is one decade point
    // spelled linearly.
    for sweep in [
        SensitivityAcSweep {
            variation: FreqVariation::Dec,
            points: 1,
            start_freq: 1.0e3,
            stop_freq: 1.0e6,
        },
        SensitivityAcSweep {
            variation: FreqVariation::Lin,
            points: 1,
            start_freq: 1.0e3,
            stop_freq: 1.0e3,
        },
    ] {
        assert!(sensitivity_sweep_from_card(&sweep).is_some(), "{sweep:?}");
    }
}

mod ac_mismatch;
mod dc_mismatch;

#[test]
fn qpac_manual_deck_preserves_authored_grid_and_all_controls() {
    let source = "QPAC import\nV1 in 0 DC 1\nR1 in out 1k\n.QPSS 1k 1414.2135623730951 1732.0508075688772 HARMS=1\n.QPAC OCT 3 2 128 SOURCE=V1 OUT=V(out,0) INLATTICE=(0,1,-1) OUTLATTICE=(-1,0,1) MAG=.2 PHASE=73 SOLVER=KRYLOV KRYLOVRESTART=16 KRYLOVCYCLES=12 LINEARTOL=2e-11 IABSTOL=3e-13 VABSTOL=4e-10\n.end\n";
    let specs = specs_for(source);
    let spec = specs
        .iter()
        .find(|s| matches!(s, AnalysisSpec::Qpac { .. }))
        .unwrap();
    let AnalysisSpec::Qpac {
        start_freq,
        stop_freq,
        points_per_unit,
        sweep,
        input_lattice,
        output_lattice,
        controls,
        ..
    } = spec
    else {
        unreachable!()
    };
    assert_eq!(
        (*start_freq, *stop_freq, *points_per_unit, *sweep),
        (2.0, 128.0, 3, FrequencySweep::Octave)
    );
    assert_eq!(input_lattice, &[0, 1, -1]);
    assert_eq!(output_lattice, &[-1, 0, 1]);
    assert_eq!(controls.magnitude, 0.2);
    assert_eq!(controls.phase_degrees, 73.0);
    assert_eq!(controls.solver.linear.restart, 16);
    assert_eq!(controls.solver.linear.max_cycles, 12);
    assert_eq!(controls.solver.linear.relative_tolerance, 2e-11);
    let card = spec.qpac_card().unwrap();
    let reparsed = specs_for(&format!(
        "QPAC rewrite\nV1 in 0 1\nR1 in out 1k\n{}\n.end\n",
        card.to_spice()
    ));
    assert_eq!(reparsed, std::slice::from_ref(spec));
}

#[test]
fn qpxf_manual_deck_preserves_native_sweep_and_complete_selections() {
    let source = "QPXF import\nV1 in 0 DC 1\nR1 in out 1k\n.QPXF OCT 3 2 128 SOURCES=ALL OUT=I(L1) MAXORDERS=(2,1,3) OUTLATTICE=(-1,0,1) AXIS=OFFSET GROUPDELAY=YES GDFLOOR=3e-9 SOLVER=KRYLOV KRYLOVRESTART=16 KRYLOVCYCLES=12 LINEARTOL=2e-11\n.end\n";
    let specs = specs_for(source);
    let spec = &specs[0];
    let AnalysisSpec::Qpxf {
        start_freq,
        stop_freq,
        points_per_unit,
        sweep,
        output_lattice,
        controls,
        group_delay,
        ..
    } = spec
    else {
        panic!("wrong imported analysis")
    };
    assert_eq!(
        (*start_freq, *stop_freq, *points_per_unit, *sweep),
        (2.0, 128.0, 3, FrequencySweep::Octave)
    );
    assert_eq!(output_lattice, &[-1, 0, 1]);
    assert!(*group_delay);
    assert_eq!(
        controls.input_sources,
        Some(rspice_core::engine::QpxfSources::AllIndependent)
    );
    assert_eq!(
        controls.input_lattices,
        Some(rspice_core::engine::QpxfInputLattices::MaxOrders(vec![
            2, 1, 3
        ]))
    );
    assert_eq!(
        controls.frequency_axis,
        rspice_core::engine::QpxfFrequencyAxis::Offset
    );
    assert_eq!(controls.branch_current.as_deref(), Some("L1"));
    assert_eq!(controls.group_delay_magnitude_floor, 3e-9);
    assert_eq!(controls.solver.restart, 16);
    assert_eq!(controls.solver.max_cycles, 12);
    assert_eq!(controls.solver.relative_tolerance, 2e-11);
    let reparsed = specs_for(&format!(
        "QPXF rewrite\nV1 in 0 1\nR1 in out 1k\n{}\n.end\n",
        spec.qpxf_card().unwrap().to_spice()
    ));
    assert_eq!(reparsed, std::slice::from_ref(spec));
}

#[test]
fn periodic_op_handoff_manual_deck_inserts_one_unambiguous_seed() {
    let card = rspice_simulation_contract::quasi_periodic_draft::QpssDraft {
        tones: "1000,1414.2135623730951".into(),
        harmonics: "1,1".into(),
        dc_initialization: true,
        ..Default::default()
    }
    .to_spec()
    .unwrap()
    .driven_qpss_config()
    .unwrap()
    .to_spice()
    .unwrap();
    for card in [card, ".hb 1000".into()] {
        for explicit in [false, true] {
            let source = format!(
                "Manual QP\nV1 out 0 1\nR1 out 0 1k\n{card}\n{}\n.end\n",
                if explicit { ".op" } else { "" }
            );
            let queue = build_manual_deck_queue(&source).unwrap();
            assert_eq!(
                queue
                    .iter()
                    .filter(|task| matches!(
                        task.spec,
                        AnalysisSpec::DcOp { .. } | AnalysisSpec::LegacyDcOp
                    ))
                    .count(),
                1
            );
            assert_eq!(
                queue
                    .iter()
                    .filter(|task| matches!(
                        task.spec,
                        AnalysisSpec::Qpss { .. } | AnalysisSpec::HarmonicBalance { .. }
                    ))
                    .count(),
                1
            );
        }
    }
}

/// A harmonic-balance carrier is read, bound and run, on every card of the
/// family that can read one.
///
/// Core's `.PAC`, `.PNOISE` and `.PXF` grammars all admit `FROM=PSS|HB`,
/// the plan binds such a card to the deck's preceding `.HB`, and the
/// engine runs it through `Engine::run_pac_from_hb_with_abort` and its two
/// siblings. This reader used to refuse all three by name with "no route
/// in the Studio" — a limitation of this crate stated as a fact about the
/// card. The route exists now, so the test that pinned the refusal is
/// replaced by one that drives it: the same three cards, in both deck
/// shapes, read into a queue whose dependent carries a harmonic-balance
/// basis, and then run through the three service entries against a real
/// converged `.HB` operating point.
#[test]
fn an_hb_carrier_accepts_the_periodic_dependents_that_can_read_it() {
    use crate::engine_services::test_entry::{ctx, parse};
    use crate::engine_services::{
        self as svc, HbRunConfig, HbToneRunConfig, PeriodicCarrierState,
        run_hb_analysis_with_dc_seed_on_materialized_with_context,
    };
    use rspice_core::abort_signal::NoAbort;
    use rspice_simulation_contract::periodic_carrier::PeriodicCarrier as CarrierSelector;

    const CIRCUIT: &str =
        "periodic\nV1 in 0 SIN(0 0.001 1Meg) AC 1\nR1 in out 1k\nC1 out 0 159.154943091895p\n";
    const HB: &str = ".hb 1Meg\n";
    const FUNDAMENTAL: f64 = 1.0e6;

    // One converged carrier for all three runs, as the plan hands the one
    // artifact to every dependent bound to that instance.
    let carrier_netlist = parse(&format!("{CIRCUIT}.end\n"));
    let operating_point = run_hb_analysis_with_dc_seed_on_materialized_with_context(
        &carrier_netlist,
        &HbRunConfig {
            tones: vec![HbToneRunConfig::new(FUNDAMENTAL, 12)],
            reltol: 1.0e-10,
            ..HbRunConfig::default()
        },
        None,
        ctx(&NoAbort),
    )
    .expect("the harmonic-balance carrier converges")
    .operating_point;

    for card in [
        ".pxf dec 10 1k 1Meg input=V1 out=out from=hb",
        ".pac dec 10 1k 1Meg input=V1 out=out from=hb",
        ".pnoise dec 10 1k 1Meg out=out from=hb",
    ] {
        for seed in ["", ".pss fund=1Meg\n"] {
            let source = format!("{CIRCUIT}{HB}{seed}{card}\n.end\n");
            let netlist = Netlist::parse(&source).unwrap_or_else(|error| {
                panic!(
                    "the engine accepts `{card}`; this case no longer tests what it claims: {error}"
                )
            });
            rspice_core::execution::DeckPlan::from_netlist(
                &netlist,
                &rspice_core::resource::ResourceLimits::default(),
            )
            .unwrap_or_else(|error| {
                panic!("the engine binds `{card}` to the deck's .HB carrier: {error}")
            });

            let tasks = build_manual_deck_queue(&source)
                .unwrap_or_else(|errors| panic!("`{card}` must read: {errors:?}"));
            let dependent = tasks
                .iter()
                .find(|task| {
                    matches!(
                        task.spec,
                        AnalysisSpec::Pac
                            | AnalysisSpec::Hbac
                            | AnalysisSpec::Pxf
                            | AnalysisSpec::Pnoise
                    )
                })
                .unwrap_or_else(|| panic!("`{card}` queues a dependent task"));
            let options = &dependent.spec_options;
            // Bound to the harmonic-balance basis, not to the `.PSS`
            // that may be sitting beside it.
            let basis = options
                .pac
                .as_ref()
                .map(|config| (config.carrier, config.pss_fundamental_freq))
                .or_else(|| {
                    options
                        .pxf
                        .as_ref()
                        .map(|config| (config.carrier, config.pss_fundamental_freq))
                })
                .or_else(|| {
                    options
                        .pnoise
                        .as_ref()
                        .map(|config| (config.carrier, config.pss_fundamental_freq))
                })
                .unwrap_or_else(|| panic!("`{card}` freezes its run configuration"));
            assert_eq!(basis.0, CarrierSelector::Hb, "`{card}`");
            assert!(
                (basis.1 - FUNDAMENTAL).abs() < 1.0,
                "`{card}` must carry the .HB fundamental, got {}",
                basis.1
            );

            // And it runs. The service entries below are the ones the
            // dispatch calls once the plan has handed over the artifact.
            let carrier = PeriodicCarrierState::HarmonicBalance(operating_point.as_ref());
            if let Some(config) = options.pac.as_ref() {
                let data = svc::run_pac_analysis_on_materialized_with_context(
                    &carrier_netlist,
                    config,
                    Some(carrier),
                    ctx(&NoAbort),
                )
                .unwrap_or_else(|error| panic!("`{card}` must run: {error}"));
                assert!(!data.frequencies.is_empty(), "`{card}`");
                assert!(!data.traces.is_empty(), "`{card}`");
            } else if let Some(config) = options.pxf.as_ref() {
                let data = svc::run_pxf_analysis_on_materialized_with_context(
                    &carrier_netlist,
                    config,
                    Some(carrier),
                    ctx(&NoAbort),
                )
                .unwrap_or_else(|error| panic!("`{card}` must run: {error}"));
                assert!(!data.transfer.is_empty(), "`{card}`");
            } else if let Some(config) = options.pnoise.as_ref() {
                let data = svc::run_pnoise_analysis_on_materialized_with_context(
                    &carrier_netlist,
                    config,
                    carrier,
                    ctx(&NoAbort),
                )
                .unwrap_or_else(|error| panic!("`{card}` must run: {error}"));
                assert!(
                    data.output_noise.iter().all(|value| *value > 0.0),
                    "`{card}` must publish a positive spectrum"
                );
            } else {
                panic!("`{card}` queues one of the three typed configurations");
            }
        }
    }
}
