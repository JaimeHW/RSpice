//! S-parameter extraction driven end to end by the real engine.
//!
//! A resistive divider has an S-matrix anyone can write down, so these settle
//! whether the whole path -- port discovery, normalization, excitation, AC
//! solve, wave extraction -- agrees with the physics rather than merely with
//! itself. The AC solve here is the engine, not a stub, which is why they live
//! out here: an analysis that reaches for the engine to test itself would put
//! `analysis` above the layer that drives it.

use rspice_core::Complex64;
use rspice_core::NoAbort;
use rspice_core::analysis::ac::AcResult;
use rspice_core::analysis::s_param::{
    ExtractError, GainAnalysis, Port, PortError, StabilityAnalysis, collect_ports,
    declare_ports_with_abort, extract_s_matrix_with_abort,
};
use rspice_core::engine::{Engine, SimulationConfig, SimulationError};
use rspice_core::netlist::Netlist;

#[test]
fn port_scattering_and_noise_read_the_load_at_run_temperature() {
    let netlist = Netlist::parse(
        "RF ambient\n.param load={TEMP}\nV1 out 0 portnum=1 z0=50\nR1 out 0 {load}\n.end",
    )
    .unwrap();
    let run = Engine::new(SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    })
    .run_sp_over_grid_with_abort(&netlist, &[1.], true, &NoAbort)
    .unwrap();
    let reflection = run.scattering.data[0].get(1, 1);
    assert!((reflection - 0.2).norm() < 1e-12);
    let expected = 4. * rspice_core::constants::K_BOLTZMANN * 348.15 / 75.;
    let density = run.port_noise.unwrap().points[0].current_correlation[0][0];
    assert!((density / expected - 1.).norm() < 1e-12);
}

#[test]
fn port_noise_uses_the_resolved_ambient_even_with_an_authored_temperature() {
    let deck =
        Netlist::parse("RF temperature\n.temp 27\nV1 out 0 portnum=1 z0=50\nR1 out 0 75\n.end")
            .unwrap();
    let hot = SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    };
    for (engine, kelvin) in [
        (Engine::new(hot.clone()), 300.15),
        (Engine::new_with_resolved_config(hot), 348.15),
        (
            Engine::try_new_for_netlist(
                Default::default(),
                &deck,
                rspice_core::SimulationConfigOverrides {
                    temperature_kelvin: Some(348.15),
                    ..Default::default()
                },
            )
            .unwrap(),
            348.15,
        ),
    ] {
        let run = engine
            .run_sp_over_grid_with_abort(&deck, &[1.], true, &NoAbort)
            .unwrap();
        let density = run.port_noise.unwrap().points[0].current_correlation[0][0];
        let expected = 4. * rspice_core::constants::K_BOLTZMANN * kelvin / 75.;
        assert!((density / expected - 1.).norm() < 1e-12);
    }
}

#[test]
fn global_shunts_load_the_port_planes_without_loading_the_generators() {
    for kind in ["V", "P"] {
        let run = |shunts: &str| {
            let netlist = Netlist::parse(&format!(
                "RF shunts\n{kind}1 a b 0 portnum=1 z0=50\n{kind}2 d 0 0 portnum=2 z0=50\n\
                 R1 a b 150\nR2 d 0 75\nR3 d a 2k\n\
                 R4 a __RSPICE_SP_V1_PORT 500\nR5 __RSPICE_SP_V1_PORT 0 150\n{shunts}\n.end"
            ))
            .unwrap();
            Engine::default()
                .run_sp_over_grid_with_abort(&netlist, &[1.], true, &NoAbort)
                .unwrap()
        };
        for (option, explicit) in [
            (
                ".options rshunt=75",
                "Ra a 0 75\nRb b 0 75\nRd d 0 75\nRx __RSPICE_SP_V1_PORT 0 75",
            ),
            (
                ".options cshunt=.001",
                "Ca a 0 .001\nCb b 0 .001\nCd d 0 .001\nCx __RSPICE_SP_V1_PORT 0 .001",
            ),
        ] {
            let actual = run(option);
            let expected = run(explicit);
            let cy = &actual.port_noise.unwrap().points[0].current_correlation;
            let reference = &expected.port_noise.unwrap().points[0].current_correlation;
            for row in 0..2 {
                for col in 0..2 {
                    let reflection = actual.scattering.data[0].get(row + 1, col + 1);
                    let target = expected.scattering.data[0].get(row + 1, col + 1);
                    assert!((reflection - target).norm() < 1e-12, "{kind} {option}");
                    assert!(
                        (cy[row][col] - reference[row][col]).norm() < 1e-33,
                        "{kind} {option}"
                    );
                }
            }
        }
    }
}

#[test]
fn global_shunts_leave_source_series_current_at_the_external_load() {
    for (source, option) in [
        ("V1", "rser=50"),
        ("P1", "z0=50"),
        ("V1", "portnum=1 z0=50"),
    ] {
        let netlist = Netlist::parse(&format!(
            "Series current\n{source} a 0 1 AC 1 {option}\nR1 a 0 150\n.options rshunt=75\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let dc = engine.run_dc_op(&netlist).unwrap();
        assert!(
            (dc.branch_current_named(source).unwrap() + 0.01).abs() < 1e-12,
            "{option}"
        );
        let ac = engine.run_ac(&netlist, &[1.]).unwrap();
        let index = ac[0]
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(source))
            .unwrap();
        assert!((ac[0].currents[index] + 0.01).norm() < 1e-12, "{option}");
    }
}

#[test]
fn configured_ports_are_resolved_after_hierarchy_and_shared_with_noise() {
    let defaults = [Port::single_ended(1, "p", 50.0)];
    for declaration in [
        "",
        "XG p 0 generator\n.subckt generator a b params: reference=75\nP1 a b portnum=1 z0={reference}\n.ends generator\n",
    ] {
        let netlist =
            Netlist::parse(&format!("* RF fallback\n{declaration}R1 p 0 100\n.end\n")).unwrap();
        let engine = Engine::default();
        let run = if declaration.is_empty() {
            engine.run_sp_over_grid_with_default_ports_and_abort(
                &netlist,
                &[10.0, 20.0],
                true,
                &defaults,
                &rspice_core::NoAbort,
            )
        } else {
            engine.run_sp_over_grid_with_abort(&netlist, &[10.0, 20.0], true, &rspice_core::NoAbort)
        }
        .unwrap();
        let expected_z0 = if declaration.is_empty() { 50.0 } else { 75.0 };
        assert_eq!(run.ports.len(), 1);
        assert_eq!(run.ports[0].z0, expected_z0);
        for point in run.scattering.data {
            let expected = (100.0 - expected_z0) / (100.0 + expected_z0);
            assert!((point.s11() - Complex64::new(expected, 0.0)).norm() < 1e-12);
        }
        let expected_noise = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.15 / 100.0;
        for point in run.port_noise.unwrap().points {
            assert!((point.current_correlation[0][0].re / expected_noise - 1.0).abs() < 1e-12);
        }
    }
}

/// A requested port on a node the circuit does not have is refused by name.
/// It once made the node itself, and the run returned an open port's matrix.
/// A node inside an instance is one the flattened circuit has.
#[test]
fn a_requested_port_on_a_node_the_circuit_does_not_have_is_refused() {
    let netlist = Netlist::parse(
        "* divider\nX1 in out half\n.subckt half a b\nR1 a m 50\nR2 m b 50\n.ends half\n\
         R3 out 0 50\n.end\n",
    )
    .unwrap();
    let run = |positive: &str, negative: &str| {
        Engine::default().run_sp_over_grid_with_default_ports_and_abort(
            &netlist,
            &[10.0],
            false,
            &[
                Port::single_ended(1, "IN", 50.0),
                Port {
                    node_neg: negative.to_owned(),
                    ..Port::single_ended(2, positive, 50.0)
                },
            ],
            &rspice_core::NoAbort,
        )
    };
    for (positive, negative, missing) in [("rfout", "0", "rfout"), ("out", "ref", "ref")] {
        let refused = run(positive, negative).unwrap_err().to_string();
        assert!(
            refused.contains(&format!(
                "port 2 names the node '{missing}', which no element of the circuit has"
            )),
            "{refused}"
        );
    }
    assert!(run("x1.m", "0").is_ok());
    assert!(run("Out", "0").is_ok());
}

#[test]
fn configured_port_fallback_obeys_element_limits_and_cancellation() {
    use rspice_core::abort_signal::CountingAbort;
    let netlist = Netlist::parse("* RF fallback\nR1 p 0 100\n.end\n").unwrap();
    let ports = [Port::single_ended(1, "p", 50.0)];
    let mut config = SimulationConfig::default();
    config.resource_limits.max_flattened_elements = 2;
    assert!(matches!(
        Engine::new(config).run_sp_over_grid_with_default_ports_and_abort(
            &netlist,
            &[10.0],
            false,
            &ports,
            &rspice_core::NoAbort,
        ),
        Err(SimulationError::ResourceLimit(_))
    ));
    let engine = Engine::default();
    let count = CountingAbort::new(usize::MAX);
    engine
        .run_sp_over_grid_with_default_ports_and_abort(&netlist, &[10.0], true, &ports, &count)
        .unwrap();
    for threshold in 0..count.count() {
        let abort = CountingAbort::new(threshold);
        let error = engine
            .run_sp_over_grid_with_default_ports_and_abort(&netlist, &[10.0], true, &ports, &abort)
            .unwrap_err();
        assert!(
            matches!(error, SimulationError::Aborted),
            "poll {threshold}: {error}"
        );
        assert_eq!(abort.polls_after_abort(), 0, "poll {threshold}");
    }
    assert_eq!(netlist.elements.len(), 1);
}

#[test]
fn multiplied_rf_terminations_preserve_bias_noise_and_declared_reference() {
    for deferred in [false, true] {
        for multiplicity in [0.5, 2.0, 4.0] {
            let resistance = if deferred { "{reference}" } else { "50" };
            let netlist = Netlist::parse(&format!(
                "* Multiplied RF source\n.subckt generator a b params: reference=50\nP1 a b DC 1 portnum=1 z0={resistance}\n.ends generator\nXG p 0 generator M={multiplicity}\nR1 p 0 100\n.end\n"
            )).unwrap();
            let engine = Engine::default();
            let bias = engine.run_dc_op(&netlist).unwrap();
            let index = bias
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("p"))
                .unwrap();
            let expected_bias = 100.0 / (100.0 + 50.0 / multiplicity);
            assert!((bias.node_voltages[index] - expected_bias).abs() < 1e-12);
            let run = engine
                .run_sp_over_grid_with_abort(&netlist, &[10.0, 20.0], true, &rspice_core::NoAbort)
                .unwrap();
            assert_eq!(run.ports[0].z0, 50.0);
            assert_eq!(run.scattering.ports[0].z0, 50.0);
            for point in run.scattering.data {
                assert!(
                    (point.s11() - Complex64::new(1.0 / 3.0, 0.0)).norm() < 1e-12,
                    "deferred={deferred}, M={multiplicity}, S11={}",
                    point.s11()
                );
            }
            let expected_noise = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.15 / 100.0;
            for point in run.port_noise.unwrap().points {
                assert!((point.current_correlation[0][0].re / expected_noise - 1.0).abs() < 1e-12);
            }
        }
    }
}

#[test]
fn unequal_multiplied_rf_ports_measure_an_ideal_through() {
    use rspice_core::abort_signal::CountingAbort;
    let netlist = Netlist::parse(
        "* Through with unequal physical and reference impedances\n.subckt generator a b params: number=1 reference=50\nP1 a b portnum={number} z0={reference}\n.ends generator\nX1 p 0 generator M=2 number=1 reference=50\nX2 q 0 generator M=0.5 number=2 reference=75\nVTHRU p q 0\n.end\n"
    ).unwrap();
    let count = CountingAbort::new(usize::MAX);
    let engine = Engine::default();
    let run = engine
        .run_sp_over_grid_with_abort(&netlist, &[10.0], false, &count)
        .unwrap();
    let point = &run.scattering.data[0];
    assert!((point.s11().re - 0.2).abs() < 1e-12);
    assert!((point.s22().re + 0.2).abs() < 1e-12);
    let transmission = 2.0 * (50.0_f64 * 75.0).sqrt() / 125.0;
    assert!((point.s21() - Complex64::new(transmission, 0.0)).norm() < 1e-12);
    assert!((point.s12() - point.s21()).norm() < 1e-12);
    for threshold in 0..count.count() {
        let abort = CountingAbort::new(threshold);
        let error = engine
            .run_sp_over_grid_with_abort(&netlist, &[10.0], false, &abort)
            .unwrap_err();
        assert!(
            matches!(error, SimulationError::Aborted),
            "poll {threshold}: {error}"
        );
        assert_eq!(abort.polls_after_abort(), 0, "poll {threshold}");
    }
}

#[test]
fn sp_resolves_hierarchical_ports_and_their_noise_terminations() {
    for source in ["V", "P"] {
        let netlist = Netlist::parse(&format!(
            "* Hierarchical RF source\n.subckt generator a b params: reference=75\n{source}1 a b DC 0 portnum=1 z0={{reference}}\n.ends generator\nXG p 0 generator reference=50\nR1 p 0 100\n.end\n"
        )).unwrap();
        let run = Engine::default()
            .run_sp_over_grid_with_abort(&netlist, &[10.0, 20.0], true, &rspice_core::NoAbort)
            .unwrap();
        assert_eq!(run.ports.len(), 1);
        assert!(run.ports[0].node_pos.eq_ignore_ascii_case("p"));
        assert_eq!(run.ports[0].z0, 50.0);
        for (scattering, noise) in run
            .scattering
            .data
            .iter()
            .zip(run.port_noise.unwrap().points)
        {
            assert!((scattering.s11() - Complex64::new(1.0 / 3.0, 0.0)).norm() < 1e-12);
            let expected = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.15 / 100.0;
            assert!((noise.current_correlation[0][0].re / expected - 1.0).abs() < 1e-12);
        }
    }
}

#[test]
fn annotated_rf_impedance_is_present_in_dc_ac_and_transient() {
    for declaration in [
        "V1 p 0 DC 1 AC 3 portnum=1 z0=50",
        "P1 p 0 DC 1 AC 3 port=1 z0=50",
        "V1 p 0 DC 1 AC 3 portnum=1 z0={reference}\n.param reference=50",
        "P1 p 0 DC {drive} AC 3 portnum=1 z0={reference}\n.param drive=1 reference=50",
        "XP p 0 source\n.subckt source a b\nV1 a b DC 1 AC 3 portnum=1 z0=50\n.ends source",
        "XP p 0 source drive=1 reference=50\n.subckt source a b params: drive=3 reference=75\nP1 a b DC {drive} AC {3*drive} portnum=1 z0={reference}\n.ends source",
    ] {
        let netlist = Netlist::parse(&format!(
            "* Physical RF impedance\n{declaration}\nR1 p 0 100\n.end\n"
        ))
        .unwrap();
        let engine = Engine::default();
        let op = engine.run_dc_op(&netlist).unwrap();
        let index = op
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("p"))
            .unwrap();
        assert!(
            (op.node_voltages[index] - 2.0 / 3.0).abs() < 1e-12,
            "{declaration}: {:?}",
            op.node_voltages
        );
        let ac = engine.run_ac(&netlist, &[10.0]).unwrap();
        let index = ac[0]
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("p"))
            .unwrap();
        assert!((ac[0].voltages[index] - Complex64::new(2.0, 0.0)).norm() < 1e-12);
        let transient = engine.run_tran(&netlist, 1e-6, 1e-7).unwrap();
        let index = transient
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("p"))
            .unwrap();
        assert!(
            transient.voltages[index]
                .iter()
                .all(|voltage| (*voltage - 2.0 / 3.0).abs() < 1e-12)
        );
    }
}

#[test]
fn rf_impedance_is_materialized_once_and_obeys_the_element_budget() {
    use rspice_core::abort_signal::CountingAbort;
    use rspice_core::analysis::s_param::normalize_ports;
    let base =
        Netlist::parse("* RF element budget\nV1 p 0 DC 1 portnum=1 z0=50\nR1 p 0 100\n.end\n")
            .unwrap();
    let mut config = SimulationConfig::default();
    config.resource_limits.max_flattened_elements = 2;
    let error = Engine::new(config.clone())
        .build_circuit(&base)
        .unwrap_err();
    assert!(matches!(error, SimulationError::ResourceLimit(limit)
        if limit.resource == rspice_core::ResourceKind::FlattenedElements && limit.requested == 3));
    let mut normalized = base.clone();
    let ports = collect_ports(&normalized).unwrap();
    let ports = normalize_ports(&mut normalized, &ports).unwrap();
    assert_eq!(ports, collect_ports(&normalized).unwrap());
    assert_eq!(normalized.elements.len(), 3);
    config.resource_limits.max_flattened_elements = 3;
    let engine = Engine::new(config);
    engine.build_circuit(&normalized).unwrap();
    let counter = CountingAbort::new(usize::MAX);
    engine.build_circuit_with_abort(&base, &counter).unwrap();
    for threshold in 0..counter.count() {
        let signal = CountingAbort::new(threshold);
        let error = engine.build_circuit_with_abort(&base, &signal).unwrap_err();
        assert!(
            matches!(error, SimulationError::Aborted),
            "poll {threshold}: {error}"
        );
        assert_eq!(signal.polls_after_abort(), 0, "poll {threshold}");
    }
}

#[test]
fn configured_and_normalized_ports_avoid_existing_helper_names() {
    for configured in [false, true] {
        let declarations = if configured {
            ""
        } else {
            "V1 p1 0 AC 7 portnum=1 z0=50\nV2 p2 0 AC 9 portnum=2 z0=50\n"
        };
        let mut netlist = Netlist::parse(&format!(
            "* Occupied helper names\n{declarations}R1 p1 p2 50\nIextra p1 p2 AC 11\nVguard1 __rspice_sp_port1_int 0 DC 1 AC 13\nVguard2 __rspice_sp_v1_port 0 DC 2 AC 17\nRguard1 __rspice_sp_port1_int 0 1k\nRguard2 __rspice_sp_v1_port 0 1k\n.end\n",
        )).unwrap();
        // Programmatically authored elements may already use the helper
        // prefix even though SPICE text requires a component designator.
        for (original, occupied) in [
            ("Rguard1", "__RSPICE_SP_PORT1"),
            ("Rguard2", "__RSPICE_SP_V1_Z0"),
        ] {
            netlist
                .elements
                .iter_mut()
                .find(|element| element.name.eq_ignore_ascii_case(original))
                .unwrap()
                .name = occupied.into();
        }
        let before = format!("{:?}", netlist.elements);
        if configured {
            let ports = [
                Port::single_ended(1, " p1 ", 50.0),
                Port::single_ended(2, "p2", 50.0),
            ];
            let declared =
                declare_ports_with_abort(&mut netlist, &ports, &rspice_core::NoAbort).unwrap();
            assert_eq!(declared, collect_ports(&netlist).unwrap());
            assert_ne!(declared[0].source_name, "__RSPICE_SP_PORT1");
            assert_eq!(declared[0].node_pos, "P1");
            assert_eq!(
                format!("{:?}", &netlist.elements[..netlist.elements.len() - 4]),
                before
            );
        }
        let run = Engine::default()
            .run_sp_over_grid_with_abort(&netlist, &[10.0, 20.0], false, &rspice_core::NoAbort)
            .unwrap();
        for point in run.scattering.data {
            let matrix = (1..=2)
                .map(|row| (1..=2).map(|column| point.get(row, column)).collect())
                .collect::<Vec<Vec<_>>>();
            assert_series_resistor(&matrix, 50.0, 50.0, 50.0);
        }
    }
}

#[test]
fn configured_port_validation_and_cancellation_leave_the_deck_unchanged() {
    use rspice_core::abort_signal::CountingAbort;
    let base = Netlist::parse("* Prepared atomically\nR1 p1 p2 50\n.end\n").unwrap();
    let ports = [
        Port::single_ended(1, "p1", 50.0),
        Port::single_ended(2, "p2", 50.0),
    ];
    let counter = CountingAbort::new(usize::MAX);
    declare_ports_with_abort(&mut base.clone(), &ports, &counter).unwrap();
    for threshold in 0..counter.count() {
        let mut netlist = base.clone();
        let before = format!("{netlist:?}");
        let signal = CountingAbort::new(threshold);
        assert!(matches!(
            declare_ports_with_abort(&mut netlist, &ports, &signal),
            Err(PortError::Aborted)
        ));
        assert_eq!(signal.polls_after_abort(), 0);
        assert_eq!(format!("{netlist:?}"), before);
    }
    for invalid in 0..4 {
        let mut netlist = base.clone();
        let before = format!("{netlist:?}");
        let mut ports = ports.clone();
        match invalid {
            0 => ports[1].z0 = f64::NAN,
            1 => ports[1].z0 = 0.0,
            2 => ports[1].node_pos = " ".into(),
            _ => ports[1].number = 1,
        }
        assert!(declare_ports_with_abort(&mut netlist, &ports, &rspice_core::NoAbort).is_err());
        assert_eq!(format!("{netlist:?}"), before);
    }
    let mut netlist = base;
    declare_ports_with_abort(&mut netlist, &ports, &rspice_core::NoAbort).unwrap();
    let before = format!("{netlist:?}");
    assert!(declare_ports_with_abort(&mut netlist, &ports, &rspice_core::NoAbort).is_err());
    assert_eq!(format!("{netlist:?}"), before);
}

fn s_at_dc(deck: &str) -> Vec<Vec<Complex64>> {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let ports = collect_ports(&netlist).expect("ports collect");
    let engine = Engine::new(SimulationConfig::default());
    let frequencies = vec![1.0];
    let s = extract_s_matrix_with_abort(
        &netlist,
        &ports,
        &frequencies,
        |driven| {
            engine
                .run_ac(driven, &frequencies)
                .map_err(|error| error.to_string())
        },
        &NoAbort,
    )
    .expect("extraction succeeds");
    (0..ports.len())
        .map(|row| (0..ports.len()).map(|col| s[row][col][0]).collect())
        .collect()
}

/// `S11 = (R + Z2 - Z1)/(Z1 + R + Z2)`, `S21 = 2 sqrt(Z1 Z2)/(Z1 + R + Z2)`.
fn assert_series_resistor(s: &[Vec<Complex64>], r: f64, z1: f64, z2: f64) {
    let total = z1 + r + z2;
    let expected = [
        [(r + z2 - z1) / total, 2.0 * (z1 * z2).sqrt() / total],
        [2.0 * (z1 * z2).sqrt() / total, (r + z1 - z2) / total],
    ];
    for (row, values) in expected.iter().enumerate() {
        for (col, value) in values.iter().enumerate() {
            assert!(
                (s[row][col].re - value).abs() < 1e-9 && s[row][col].im.abs() < 1e-9,
                "S[{row}][{col}] = {}, expected {value}",
                s[row][col]
            );
        }
    }
}

#[test]
fn xyce_port_elements_produce_the_closed_form_s_matrix() {
    let s = s_at_dc(
        "* series resistor between two P ports\n\
         P1 p1 0 PORT=1 Z0=75 AC 1\n\
         R1 p1 p2 50\n\
         P2 p2 0 PORT=2 Z0=50\n\
         .ac lin 1 1 1\n\
         .end\n",
    );
    assert_series_resistor(&s, 50.0, 75.0, 50.0);
}

/// The same network declared the ngspice way must measure the same, or the two
/// front-end spellings describe different circuits.
#[test]
fn annotated_sources_produce_the_same_s_matrix_as_port_elements() {
    let s = s_at_dc(
        "* series resistor between two annotated ports\n\
         V1 p1 0 DC 0 AC 1 portnum=1 z0=75\n\
         R1 p1 p2 50\n\
         V2 p2 0 DC 0 AC 0 portnum=2 z0=50\n\
         .ac lin 1 1 1\n\
         .end\n",
    );
    assert_series_resistor(&s, 50.0, 75.0, 50.0);
}

#[test]
fn nonpositive_port_impedance_is_refused_while_parsing() {
    let error = Netlist::parse(
        "* nonpositive port impedance\nV1 a 0 AC 1 portnum 1 z0 -1\nR1 a 0 50\n.end",
    )
    .expect_err("a negative z0 cannot describe a reference plane");
    assert!(error.to_string().contains("positive impedance"), "{error}");
}

#[test]
fn differential_ports_keep_reciprocity_below_the_common_mode_roundoff() {
    // The ground path is in parallel with R2. It and R3 leave 5H/3
    // between the two ports. Exercise both nodal and branch terminations.
    for (kind, h, z1, z2, other, sign) in [
        ("V", 1e9, 1f64, 1f64, "c d", 1.),
        ("V", 1e18, 50., 75., "c d", 1.),
        ("P", 1e22, 50., 75., "d c", -1.),
    ] {
        let deck = format!(
            "Differential bridge\n{kind}1 a b 0 portnum=1 z0={z1}\n{kind}2 {other} 0 portnum=2 z0={z2}\n\
             R2 a c {h:e}\nR3 b d {h:e}\nR5 a 0 {h:e}\nR6 c 0 {h:e}\n.end\n"
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let run = Engine::default()
            .run_sp_over_grid_with_abort(&netlist, &[1.], false, &NoAbort)
            .unwrap();
        let expected = sign * 2. * (z1 * z2).sqrt() / (z1 + z2 + 5. * h / 3.);
        let point = &run.scattering.data[0];
        let callback = s_at_dc(&deck);
        for gain in [
            point.get(1, 2),
            point.get(2, 1),
            callback[0][1],
            callback[1][0],
        ] {
            assert!((gain / expected - 1.).norm() < 1e-9, "{gain} vs {expected}");
        }
    }
}

#[test]
fn a_matched_floating_port_retains_the_applied_drive() {
    let deck = "Matched port\nV1 a b 0 portnum=1 z0=1\nVS a m 0\nR1 m b 1\nH1 b 0 VS 1e18\n.end\n";
    let netlist = Netlist::parse(deck).unwrap();
    let run = Engine::default()
        .run_sp_over_grid_with_abort(&netlist, &[1.], false, &NoAbort)
        .unwrap();
    assert!(run.scattering.data[0].s11().norm() < 1e-12);
    assert!(s_at_dc(deck)[0][0].norm() < 1e-12);
}

#[test]
fn callback_preserves_measured_drop_without_a_reliable_series_current() {
    let mut deck = Netlist::parse("Port\nV1 a b 0 portnum=1 z0=1\n.end\n").unwrap();
    let ports = collect_ports(&deck).unwrap();
    let measured = 1e9 + 0.12345678;
    for (branch, current, shunt) in [
        ("Vother", -0.87654322, None),
        ("V1", 1., None),
        ("V1", -0.87654322, Some(1e9)),
    ] {
        deck.options.rshunt = shunt;
        let s = extract_s_matrix_with_abort(
            &deck,
            &ports,
            &[1.],
            |driven| {
                let q = driven.elements[0].nodes[0].clone();
                Ok::<_, String>(vec![AcResult {
                    frequency: 1.,
                    node_names: vec!["a".into(), "b".into(), q].into(),
                    voltages: vec![measured.into(), 1e9.into(), (1e9 + 1.).into()],
                    branch_names: vec![branch.into()].into(),
                    currents: vec![current.into()],
                    unlisted_labels: Default::default(),
                }])
            },
            &NoAbort,
        )
        .unwrap();
        assert_eq!(s[0][0][0].re, 2. * (measured - 1e9) - 1.);
    }
}

#[test]
fn reciprocal_three_port_stays_symmetric_under_unequal_references() {
    // Theory: power-wave S and its transpose are both functions of D Y D, which
    // is symmetric whenever Y is, so reciprocity survives unequal z0.
    let netlist = Netlist::parse(
        "* Three-port, non-uniform reference impedances\n\
         V1 p1 0 DC 0 AC 1 portnum 1 z0 50\n\
         V2 p2 0 DC 0 AC 0 portnum 2 z0 75\n\
         V3 p3 0 DC 0 AC 0 portnum 3 z0 50\n\
         R1 p1 mid 25\n\
         R2 p2 mid 40\n\
         R3 p3 mid 60\n\
         C1 mid 0 1n\n\
         L1 p1 lx 1u\n\
         R4 lx p3 10\n\
         .end\n",
    )
    .unwrap();
    let frequencies = [1.0e6, 3.16e6, 1.0e7, 3.16e7, 1.0e8];
    let run = Engine::default()
        .run_sp_over_grid_with_abort(&netlist, &frequencies, false, &rspice_core::NoAbort)
        .unwrap();
    let z0: Vec<f64> = run.ports.iter().map(|port| port.z0).collect();
    assert_eq!(z0, [50.0, 75.0, 50.0]);
    assert_eq!(run.scattering.data.len(), frequencies.len());
    for point in &run.scattering.data {
        for output in 1..=3 {
            for input in output + 1..=3 {
                let forward = point.get(output, input);
                let reverse = point.get(input, output);
                assert!(
                    (forward - reverse).norm() <= 1e-15 + 1e-12 * reverse.norm(),
                    "S{output}{input} {forward} != S{input}{output} {reverse} at {} Hz",
                    point.frequency
                );
            }
        }
    }
}

#[test]
fn resistive_tee_stability_and_gain_match_their_closed_forms() {
    // Theory: every S-parameter of this 50 Ohm tee is exactly 0.25, so
    // Delta = 0, K = 7, mu = mu' = 3, MSG = 0 dB and MAG = 10 log10(7 - sqrt 48).
    let netlist = Netlist::parse(
        "* Resistive two-port\n\
         V1 in 0 AC 0 portnum=1 z0=50\n\
         V2 out 0 AC 0 portnum=2 z0=50\n\
         R1 in mid 50\n\
         R2 mid 0 50\n\
         R3 mid out 50\n\
         .end\n",
    )
    .unwrap();
    let run = Engine::default()
        .run_sp_over_grid_with_abort(&netlist, &[1e9, 2e9, 5e9], false, &rspice_core::NoAbort)
        .unwrap();
    let assert_rel = |label: &str, actual: f64, expected: f64| {
        assert!(
            (actual - expected).abs() <= 1e-9 * expected.abs(),
            "{label}: {actual} != {expected}"
        );
    };
    assert_eq!(run.scattering.data.len(), 3);
    for point in &run.scattering.data {
        let stability = StabilityAnalysis::from_s_matrix(point);
        assert_rel("K", stability.k_factor, 7.0);
        assert_rel("mu", stability.mu_factor, 3.0);
        assert_rel("mu'", stability.mu_prime, 3.0);
        assert!(stability.delta.norm() <= 1e-12, "Delta {}", stability.delta);
        assert!(stability.unconditionally_stable);
        let gain = GainAnalysis::from_s_matrix(point);
        assert!(gain.msg_db.abs() <= 1e-9, "MSG {} dB", gain.msg_db);
        assert_rel("MAG", gain.mag_db, 10.0 * (7.0 - 48.0_f64.sqrt()).log10());
        assert_rel("|S21|^2", gain.s21_gain_db, 20.0 * 0.25_f64.log10());
        assert_rel(
            "|S21|^2 against S21",
            gain.s21_gain_db,
            20.0 * point.s21().norm().log10(),
        );
    }
}

#[test]
fn missing_declared_port_node_fails_instead_of_becoming_zero_volts() {
    let netlist =
        Netlist::parse("* missing port result basis\nP1 p1 0 PORT=1 Z0=50\nR1 p1 0 50\n.end\n")
            .expect("deck parses");
    let ports = collect_ports(&netlist).expect("ports collect");
    let error = extract_s_matrix_with_abort(
        &netlist,
        &ports,
        &[1.0],
        |_| {
            Ok::<_, String>(vec![AcResult {
                unlisted_labels: Default::default(),
                frequency: 1.0,
                node_names: vec!["different".to_string()].into(),
                branch_names: Default::default(),
                voltages: vec![Complex64::new(0.5, 0.0)],
                currents: Vec::new(),
            }])
        },
        &NoAbort,
    )
    .expect_err("a missing port coordinate cannot be measured as zero");

    assert!(matches!(
        error,
        ExtractError::MissingNodeVoltage { ref node, .. } if node.eq_ignore_ascii_case("p1")
    ));
}

#[test]
fn sp_preserves_resource_limits_reached_inside_the_ac_solve() {
    let netlist =
        Netlist::parse("* SP resource contract\nV1 p1 0 AC 1 portnum=1\nR1 p1 0 50\n.end\n")
            .unwrap();
    let mut config = SimulationConfig::default();
    config.resource_limits.max_matrix_unknowns = 1;
    let error = Engine::new(config)
        .run_sp_over_grid_with_abort(&netlist, &[1.0], false, &rspice_core::NoAbort)
        .expect_err("port normalization exceeds the configured equation budget");
    assert!(
        matches!(error, SimulationError::ResourceLimit(_)),
        "{error:?}"
    );
}

#[test]
fn sp_bounds_the_full_port_cube_before_allocating_it() {
    let mut deck = String::from("* Five independently matched ports\n");
    for port in 1..=5 {
        deck.push_str(&format!(
            "P{port} p{port} 0 PORT={port} Z0=50\nR{port} p{port} 0 50\n",
        ));
    }
    deck.push_str(".end\n");
    let netlist = Netlist::parse(&deck).unwrap();
    let mut config = SimulationConfig::default();
    // Each AC solve fits (15 complex unknowns plus frequency), but the
    // assembled 5-by-5 complex S-matrix and its frequency need 51 values.
    config.resource_limits.max_result_values = 40;
    let outcome = Engine::new(config).run_sp_over_grid_with_abort(
        &netlist,
        &[1.0],
        false,
        &rspice_core::NoAbort,
    );
    let Err(SimulationError::ResourceLimit(limit)) = outcome else {
        panic!("the assembled S-matrix must respect the result budget: {outcome:?}");
    };
    assert_eq!(limit.resource, rspice_core::ResourceKind::ResultValues);
    assert_eq!(limit.requested, 51);
    assert_eq!(limit.limit, 40);
}

#[test]
fn xyce_named_gnd_port_is_an_ordinary_measured_node() {
    for configured in [false, true] {
        let declaration = if configured {
            ""
        } else {
            "P1 GND 0 PORT=1 Z0=50\n"
        };
        let mut netlist = Netlist::parse_with_options(
            &format!("* GND is a real Xyce node\n{declaration}R1 GND 0 100\n.end\n"),
            rspice_core::netlist::NetlistParseOptions {
                expression_dialect: rspice_core::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .unwrap();
        if configured {
            let ports = [Port::single_ended(1, "gnd", 50.0)];
            let declared =
                declare_ports_with_abort(&mut netlist, &ports, &rspice_core::NoAbort).unwrap();
            assert_eq!(declared[0].node_pos, "GND");
        }
        let result = Engine::default()
            .run_sp_over_grid_with_abort(&netlist, &[1.0], false, &rspice_core::NoAbort)
            .expect("an ordinary node named GND can be a port reference plane");
        let reflection = result.scattering.data[0].s11();
        assert!(
            (reflection - Complex64::new(1.0 / 3.0, 0.0)).norm() < 1e-12,
            "a 100-ohm load on a 50-ohm port must reflect one third, got {reflection}",
        );
    }
}

#[test]
fn sp_noise_conversion_preserves_standalone_probes_and_cancellation() {
    use rspice_core::abort_signal::CountingAbort;
    let netlist =
        Netlist::parse("* Physical noise probe\nP1 p 0 PORT=1 Z0=50\nR1 p 0 100\n.end\n").unwrap();
    let engine = Engine::default();
    let temperature = 300.15;
    let kt4 = 4.0 * 1.380649e-23 * temperature;
    let standalone = engine
        .run_port_noise_correlation_with_abort(
            &netlist,
            &["P1".into()],
            &[10.0],
            temperature,
            &rspice_core::NoAbort,
        )
        .unwrap();
    // The standalone API observes current through the actual voltage source:
    // both resistors remain in series and both contribute thermal noise.
    assert!((standalone[0].current_correlation[0][0].re / (kt4 / 150.0) - 1.0).abs() < 1e-10);
    let count = CountingAbort::new(usize::MAX);
    let result = engine
        .run_sp_over_grid_with_abort(&netlist, &[10.0], true, &count)
        .unwrap();
    let intrinsic = result.port_noise.unwrap().points[0].current_correlation[0][0];
    assert!((intrinsic.re / (kt4 / 100.0) - 1.0).abs() < 1e-10);
    for threshold in 0..count.count() {
        let abort = CountingAbort::new(threshold);
        let error = engine
            .run_sp_over_grid_with_abort(&netlist, &[10.0], true, &abort)
            .unwrap_err();
        assert!(
            matches!(error, SimulationError::Aborted),
            "poll {threshold}: {error}"
        );
        assert_eq!(abort.polls_after_abort(), 0, "poll {threshold}");
    }
}

#[test]
fn sp_noise_distinguishes_coherent_series_loss_from_a_weak_input_shunt() {
    // The 10 GΩ shunt adds less than one ULP to the 10 nΩ lead's
    // short-circuit noise power. Its independent term still moves the
    // optimum source conductance from zero to 0.1 S.
    let r = 1e-8_f64;
    for (nodes, first) in [("a b", true), ("b a", false)] {
        for shunt in [0.0_f64, 1e-10] {
            let extra = if shunt > 0.0 { "Rsh a b 1e10\n" } else { "" };
            let lead = "Rx a c 1e-8\n";
            let (left, right) = if first { (extra, lead) } else { (lead, extra) };
            let netlist = Netlist::parse(&format!(
                "Differential series loss\nVI {nodes} 0 portnum=1 z0=50\nVO c d 0 portnum=2 z0=50\n\
                 {left}{right}Vd b d 0\nRg b 0 31 noiseless\n.end"
            ))
            .unwrap();
            let run = Engine::default()
                .run_sp_over_grid_with_abort(&netlist, &[1.0], true, &rspice_core::NoAbort)
                .unwrap();
            let noise = run.port_noise.unwrap().two_port.unwrap()[0];
            let optimum = (shunt * shunt + shunt / r).sqrt();
            let reflection = (0.02 - optimum) / (0.02 + optimum);
            assert!((noise.optimum_source_reflection - reflection).norm() < 1e-8);
            assert!((noise.noise_resistance / r - 1.0).abs() < 1e-8);
            let excess = 50.0 * (shunt + r * (0.02 + shunt).powi(2));
            assert!((noise.noise_factor - 1.0 - excess).abs() < 1e-14);
        }
    }
}

#[test]
fn complex_gain_preserves_a_single_series_noise_source() {
    // Only Rx is noisy. Referred to the input, it is a pure series
    // source even though the two short-circuit currents differ in phase.
    let netlist = Netlist::parse(
        "Coherent port currents\nVI b a 0 portnum=1 z0=50\nVO c d 0 portnum=2 z0=50\n\
         Rx a x 31\nRb x b 81 noiseless\nRo c d 160 noiseless\nG1 c d x b 0.027\n\
         Rg b 0 31 noiseless\nRh d 0 55 noiseless\nCb x b .003\nCo c d .009\n.end",
    )
    .unwrap();
    let run = Engine::default()
        .run_sp_over_grid_with_abort(&netlist, &[1.0], true, &rspice_core::NoAbort)
        .unwrap();
    let noise = run.port_noise.unwrap().two_port.unwrap()[0];
    assert!((noise.optimum_source_reflection - 1.0).norm() < 1e-12);
    assert!((noise.minimum_noise_factor - 1.0).abs() < 1e-12);
    assert!((noise.noise_factor - 1.62).abs() < 1e-12);
}

#[test]
fn sp_noise_includes_controlled_sources_driven_by_a_port_current() {
    // Shorting both ports leaves Rin's Norton noise at the input. F or H
    // copies it to the output, where Ro adds independent current noise.
    for (source, output, devices, gain) in [
        ("V1", "V2 c b", "F1 c b V1 2\nRo c b 83", -2.),
        ("P1", "P2 b c", "F1 c b P1 2\nRo c b 83", 2.),
        ("V1", "V2 c d", "H1 x d V1 166\nRo c x 83\nRh d 0 55", 2.),
    ] {
        let netlist = Netlist::parse(&format!(
            "Port current control\n{output} 0 portnum=2 z0=83\n{source} a b 0 portnum=1 z0=50\n\
             Rin a b 31\nRg b 0 31\n{devices}\n.end"
        ))
        .unwrap();
        let run = Engine::default()
            .run_sp_over_grid_with_abort(&netlist, &[1.], true, &NoAbort)
            .unwrap();
        let s21 = -gain * (50_f64 * 83.).sqrt() / 81.;
        assert!((run.scattering.data[0].s21() - s21).norm() < 1e-12);
        let noise = run.port_noise.unwrap();
        let cy = &noise.points[0].current_correlation;
        let kt4 = 4. * rspice_core::constants::K_BOLTZMANN * 300.15;
        assert!((cy[0][0] / kt4 - 1. / 31.).norm() < 1e-12);
        assert!((cy[0][1] / kt4 - gain / 31.).norm() < 1e-12);
        assert!((cy[1][1] / kt4 - (4. / 31. + 1. / 83.)).norm() < 1e-12);
        let factor = 1. + 31. / 50. + 81_f64.powi(2) / (4. * 83. * 50.);
        assert!((noise.two_port.unwrap()[0].noise_factor - factor).abs() < 1e-12);
    }
}

#[test]
fn sp_noise_rejects_a_shorted_reference_plane_without_a_norton_representation() {
    let netlist = Netlist::parse("* Shorted port\nP1 0 0 PORT=1 Z0=50\n.end\n").unwrap();
    let error = Engine::default()
        .run_sp_over_grid_with_abort(&netlist, &[10.0], true, &rspice_core::NoAbort)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("no finite Norton representation"),
        "{error}"
    );
}

#[test]
#[cfg(all(
    feature = "veriloga-model-diode-cmc",
    feature = "veriloga-builtins-noise"
))]
fn sp_physical_ports_preserve_generated_diode_noise_at_the_same_bias() {
    let device = "D1 p 0 dmod\n.model dmod D level=2002\n.end\n";
    let physical = Netlist::parse(&format!(
        "* Generated diode\nP1 p 0 DC 0.7 PORT=1 Z0=50\n{device}",
    ))
    .unwrap();
    let engine = Engine::default();
    let bias = engine.run_dc_op(&physical).unwrap();
    let index = bias
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("p"))
        .unwrap();
    let ideal = Netlist::parse(&format!(
        "* Same diode bias with a short-circuit probe\nV1 p 0 DC {:.17e}\n{device}",
        bias.node_voltages[index],
    ))
    .unwrap();
    let frequencies = [1e3, 1e6];
    let reference = engine
        .run_port_noise_correlation_with_abort(
            &ideal,
            &["V1".into()],
            &frequencies,
            300.15,
            &rspice_core::NoAbort,
        )
        .unwrap();
    let actual = engine
        .run_sp_over_grid_with_abort(&physical, &frequencies, true, &rspice_core::NoAbort)
        .unwrap()
        .port_noise
        .unwrap();
    for (actual, reference) in actual.points.iter().zip(reference) {
        let expected = reference.current_correlation[0][0].re;
        assert!(expected > 0.0 && expected.is_finite(), "{expected}");
        assert!((actual.current_correlation[0][0].re / expected - 1.0).abs() < 1e-7);
    }
}

#[test]
fn differential_port_noise_recovers_the_shunt_current_at_both_reference_planes() {
    // Only the 1 GΩ shunt is noisy. Its Norton current divides between
    // the parallel pair and the 5H/3 path through the shorted port.
    let kt4 = 4. * rspice_core::constants::K_BOLTZMANN * 300.15;
    let r: f64 = 1. / (1. + 1e-9);
    let expected = kt4 / 1e9 * (r / (r + 5e18 / 3.)).powi(2);
    let engine = Engine::default();
    for port in [
        "VO out ref 0",
        "VO out ref 0 portnum=1 z0=50",
        "P1 ref out portnum=1 z0=75",
    ] {
        let deck = Netlist::parse(&format!(
            "Shunt noise\n{port}\nR1 a b 1 noiseless\nR01 a b 1e9\n\
             R2 a out 1e18 noiseless\nR3 b ref 1e18 noiseless\n\
             R5 a 0 1e18 noiseless\nR6 out 0 1e18 noiseless\n.end"
        ))
        .unwrap();
        let points = if port.contains("portnum") {
            engine
                .run_sp_over_grid_with_abort(&deck, &[1.], true, &NoAbort)
                .unwrap()
                .port_noise
                .unwrap()
                .points
        } else {
            engine
                .run_port_noise_correlation_with_abort(
                    &deck,
                    &["VO".into()],
                    &[1.],
                    300.15,
                    &NoAbort,
                )
                .unwrap()
        };
        let actual = points[0].current_correlation[0][0];
        assert!(
            (actual / expected - 1.).norm() < 1e-9,
            "{port}: {actual} vs {expected}"
        );
    }
}

#[test]
fn differential_port_noise_preserves_the_observed_branch_selector() {
    // The short carries all the resistor noise. Feedback raises both
    // adjoint coordinates without changing their unit difference.
    let deck = Netlist::parse(
        "Port selector\nVP a b 0\nR0 a 0 1 noiseless\nR1 a b 1e9\nG1 a b a 0 1e10\n.end",
    )
    .unwrap();
    let run = Engine::default()
        .run_port_noise_correlation_with_abort(&deck, &["VP".into()], &[1.], 300.15, &NoAbort)
        .unwrap();
    let expected = 4. * rspice_core::constants::K_BOLTZMANN * 300.15 / 1e9;
    assert!((run[0].current_correlation[0][0] / expected - 1.).norm() < 1e-9);
}

#[test]
fn port_noise_keeps_small_cross_terms_and_large_finite_correlations() {
    let cy = |gains: &[(f64, f64)]| {
        let mut deck = String::from("Independent thermal sources\nVP p 0 0\nVQ q 0 0\n");
        for (i, (p, q)) in gains.iter().enumerate() {
            deck.push_str(&format!(
                "R{i} a{i} 0 1\nGP{i} p 0 a{i} 0 {p:e}\nGQ{i} q 0 a{i} 0 {q:e}\n"
            ));
        }
        let netlist = Netlist::parse(&(deck + ".end")).unwrap();
        Engine::default()
            .run_port_noise_correlation_with_abort(
                &netlist,
                &["VP".into(), "VQ".into()],
                &[1.],
                300.15,
                &NoAbort,
            )
            .map(|mut points| points.remove(0).current_correlation)
    };
    let kt4 = 4. * rspice_core::constants::K_BOLTZMANN * 300.15;
    let mut gains = [(1e9, 1e9), (1., 1.), (1e9, -1e9)];
    for _ in 0..gains.len() {
        let small = cy(&gains).unwrap();
        assert!((small[0][1] / kt4 - 1.).norm() < 1e-12);
        assert_eq!(small[0][1], small[1][0].conj());
        gains.rotate_left(1);
    }

    let large = cy(&[(8e163, -8e163)]).unwrap();
    let expected = kt4 * 8e163 * 8e163;
    assert!((large[0][1] / expected + 1.).norm() < 1e-12);
    assert_eq!(large[0][1], large[1][0].conj());
    assert!(
        matches!(cy(&[(8e163, 8e163); 2]), Err(SimulationError::Circuit(message)) if message.contains("covariance overflowed"))
    );
}

#[test]
fn sp_noise_excludes_port_loading_and_termination_noise() {
    // A passive RC star has Cy = 4 k T Re(Y). Eliminating the star node gives
    // Yij = delta_ij gi - gi gj / (g_ground + sum(g) + j omega C).
    // This independent expression covers complex transfer, cross correlation,
    // unequal impedances, differential planes and mixed port realizations.
    let temperature = 300.15;
    let kt4 = 4.0 * 1.380649e-23 * temperature;
    let frequencies = [1e5, 1e6, 1e7];
    for count in 1..=3 {
        let conductance = (0..count)
            .map(|index| 1.0 / (30.0 + 10.0 * index as f64))
            .collect::<Vec<_>>();
        let total = 0.01 + conductance.iter().sum::<f64>();
        for mask in 0..=(1 << count) {
            let configured = mask == 1 << count;
            let mut deck = String::from("* Analytic DUT noise\nRg mid 0 100\nC1 mid 0 1n\n");
            let mut ports = Vec::new();
            for (index, &g) in conductance.iter().enumerate() {
                let number = index + 1;
                let z0 = 50.0 + 25.0 * index as f64;
                deck.push_str(&format!(
                    "R{number} p{number} mid {}\nVREF{number} ref{number} 0 DC {}\n",
                    1.0 / g,
                    0.1 * number as f64,
                ));
                if !configured {
                    let source = if mask & (1 << index) == 0 { "V" } else { "P" };
                    deck.push_str(&format!(
                        "{source}{number} p{number} ref{number} PORTNUM={number} Z0={z0}\n"
                    ));
                }
                ports.push(Port {
                    number,
                    node_pos: format!("p{number}"),
                    node_neg: format!("ref{number}"),
                    z0,
                });
            }
            deck.push_str(".end\n");
            let mut netlist = Netlist::parse(&deck).unwrap();
            if configured {
                declare_ports_with_abort(&mut netlist, &ports, &rspice_core::NoAbort).unwrap();
            }
            let run = Engine::default()
                .run_sp_over_grid_with_abort(&netlist, &frequencies, true, &rspice_core::NoAbort)
                .unwrap_or_else(|error| panic!("count={count}, mask={mask}: {error}"));
            let noise = run.port_noise.unwrap();
            for point in noise.points {
                let denominator =
                    Complex64::new(total, std::f64::consts::TAU * point.frequency * 1e-9);
                for row in 0..count {
                    for column in 0..count {
                        let admittance =
                            Complex64::new(if row == column { conductance[row] } else { 0.0 }, 0.0)
                                - conductance[row] * conductance[column] / denominator;
                        let expected = kt4 * admittance.re;
                        let actual = point.current_correlation[row][column];
                        assert!(
                            (actual.re - expected).abs() < 1e-10 * expected.abs()
                                && actual.im.abs() < 1e-10 * expected.abs(),
                            "count={count}, mask={mask}, f={}, Cy({row},{column})={actual}, expected {expected}",
                            point.frequency,
                        );
                    }
                }
            }
        }
    }
}
