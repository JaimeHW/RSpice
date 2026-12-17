//! Public-API controls shared with the CLI replay in testdata/core-engine.
use rspice_core::NoAbort;
use rspice_core::engine::Engine;
use rspice_core::netlist::{AnalysisCommand, DcSweepSpec, Netlist};

const FIXTURES: &str = include_str!("../testdata/core-engine/fixtures.txt");

fn deck(name: &str) -> Netlist {
    let text = FIXTURES
        .split("@@ ")
        .filter_map(|part| part.split_once('\n'))
        .find_map(|(file, contents)| (file.trim_end() == name).then_some(contents))
        .expect("audit fixture");
    Netlist::parse(text).expect("audit fixture parses")
}

fn check_sweep(name: &str, node: &str, coordinates: &[f64], expected: &[f64]) {
    let netlist = deck(name);
    let [
        AnalysisCommand::Dc {
            source,
            start,
            stop,
            step,
            sweep2,
            ..
        },
    ] = netlist.analyses.as_slice()
    else {
        panic!("{name}: expected one .dc");
    };
    let points = Engine::default()
        .run_dc_sweep2_spec_with_report_and_abort(
            &netlist,
            source,
            &DcSweepSpec::linear(*start, *stop, *step),
            sweep2.as_ref(),
            &NoAbort,
        )
        .expect("sweep solves");
    assert_eq!(points.len(), expected.len());
    assert_eq!(points.len(), coordinates.len());
    for ((point, &coordinate), &target) in points.iter().zip(coordinates).zip(expected) {
        assert_eq!(point.sweep_value, coordinate);
        let voltage = point.result.try_voltage_named(node).expect("node voltage");
        assert!(
            (voltage - target).abs() <= 1e-10_f64.max(1e-5 * target.abs()),
            "{name} {source}={coordinate}: {voltage} expected {target}"
        );
    }
}

#[test]
fn nested_resistance_then_voltage() {
    check_sweep(
        "dc2R.cir",
        "out",
        &[1000., 2000., 1000., 2000.],
        &[0.5, 1. / 3., 1., 2. / 3.],
    );
}

#[test]
fn nested_voltage_then_resistance() {
    check_sweep(
        "dc2Rswap.cir",
        "out",
        &[1., 2., 1., 2.],
        &[0.5, 1., 1. / 3., 2. / 3.],
    );
}

#[test]
fn dc_temperature_reaches_both_folded_and_behavioral_expressions() {
    let temperatures = [20., 30., 40.];
    for node in ["in", "out"] {
        check_sweep("dctemp.cir", node, &temperatures, &temperatures);
    }
}

#[test]
fn inductor_shunts_span_the_external_terminals() {
    let engine = Engine::default();
    let op = engine.run_dc_op(&deck("ind_dc.cir")).unwrap();
    assert!((op.try_voltage_named("out").unwrap() - 1. / 3.).abs() < 1e-10);
    assert!((op.branch_current_named("V1").unwrap() + 1. / 15.).abs() < 1e-10);
    assert!((op.branch_current_named("L1").unwrap() - 1. / 15.).abs() < 1e-10);
    assert!((op.try_dc_observable_named("N(L1_BRANCH)").unwrap() - 1. / 30.).abs() < 1e-10);
    let explicit = Netlist::parse(
        "explicit parasitics\nV1 in 0 AC 1\nR1 in out 10\nRs out x 10\n\
         L1 x 0 1n Rser=0\nRp out 0 10\nCp out 0 1n\n.end\n",
    )
    .unwrap();
    compare_ac(&deck("par_topo.cir"), &explicit, &[10., 1e9]);
}

fn compare_ac(actual: &Netlist, reference: &Netlist, frequencies: &[f64]) {
    let response = |netlist| {
        Engine::default()
            .run_ac(netlist, frequencies)
            .unwrap()
            .into_iter()
            .map(|p| {
                let out = p.node_names.iter().position(|name| name == "OUT").unwrap();
                let input = p.branch_names.iter().position(|name| name == "V1").unwrap();
                (p.voltages[out], p.currents[input])
            })
            .collect::<Vec<_>>()
    };
    let a = response(actual);
    let b = response(reference);
    assert_eq!(a.len(), frequencies.len());
    assert_eq!(a.len(), b.len());
    for ((v, i), (v_ref, i_ref)) in a.into_iter().zip(b) {
        assert!((v - v_ref).norm() < 1e-9);
        assert!((i - i_ref).norm() < 1e-9);
    }
}

#[test]
fn terminal_currents_include_shunts_without_an_extra_sense_branch() {
    let engine = Engine::default();
    for (name, body, branches) in [
        ("L1", "L1 out 0 1m Rser=10 Rpar=10 Cpar=1n", 2),
        ("C1", "C1 out 0 1u Rser=10 Rpar=10", 1),
        ("C1", "C1 out 0 1u Lser=100n Rser=10 Rpar=10 M=2", 2),
    ] {
        let netlist = Netlist::parse(&format!(
            "composite terminal\nV1 in 0 DC 1 AC 1 PWL(0 1 1u 2 2u 2)\n\
             R1 in out 10\n{body}\n.save I(*)\n.end\n"
        ))
        .unwrap();
        assert_eq!(
            engine.build_circuit(&netlist).unwrap().num_branches(),
            branches
        );
        let op = engine.run_dc_op(&netlist).unwrap();
        assert!(
            (op.branch_current_named("V1").unwrap() + op.branch_current_named(name).unwrap()).abs()
                < 1e-9
        );
        for point in engine.run_ac(&netlist, &[10., 1e6, 1e9]).unwrap() {
            let current = |device| {
                point.currents[point.branch_names.iter().position(|n| n == device).unwrap()]
            };
            assert!((current("V1") + current(name)).norm() < 1e-8);
        }
        let tran = engine.run_tran(&netlist, 2e-6, 1e-9).unwrap();
        let source = tran.try_branch_current_waveform_named("V1").unwrap();
        let terminal = tran.try_branch_current_waveform_named(name).unwrap();
        assert_eq!(source.len(), tran.time.len());
        assert_eq!(source.len(), terminal.len());
        for (i, (&a, &b)) in source.iter().zip(terminal).enumerate() {
            assert!(
                (a + b).abs() < 1e-6,
                "{name} at {} s, source {a}, terminal {b}",
                tran.time[i]
            );
        }
    }
}

#[test]
fn noise_and_distortion_retain_the_same_terminal_phasors_as_ac() {
    let engine = Engine::default();
    for (name, body) in [
        ("L1", "L1 out 0 1m Rser=10 Rpar=10 Cpar=1n"),
        ("C1", "C1 out 0 1u Rser=10 Rpar=10"),
    ] {
        let netlist = Netlist::parse(&format!(
            "terminal phasors\nV1 in 0 AC 1 DISTOF1 1\nR1 in out 10\n{body}\n.end\n"
        ))
        .unwrap();
        let node = engine
            .build_circuit(&netlist)
            .unwrap()
            .get_node_by_name("out")
            .unwrap();
        let ac = engine.run_ac(&netlist, &[1e3]).unwrap().remove(0);
        let noise = engine
            .run_noise(&netlist, node, &[1e3], 300.15)
            .unwrap()
            .remove(0);
        let distortion = engine
            .run_distortion_with_abort(&netlist, &[1e3], None, &NoAbort)
            .unwrap();
        let fundamental = &distortion.points[0].fundamental_f1;
        let terminal = ac.branch_names.iter().position(|n| n == name).unwrap();
        assert_eq!(ac.branch_names, noise.branch_names);
        assert_eq!(ac.branch_names, fundamental.branch_names);
        assert!((ac.currents[terminal] - noise.currents[terminal]).norm() < 1e-10);
        assert!((ac.currents[terminal] - fundamental.currents[terminal]).norm() < 1e-10);
    }
}

#[test]
fn explicit_meter_and_behavioral_read_see_the_complete_outer_terminal() {
    use rspice_core::netlist::TerminalCurrentProbe;
    let engine = Engine::default();
    for (name, body, expected) in [
        ("L1", "L1 out 0 1m Rser=10 Rpar=10", 1. / 15.),
        ("C1", "C1 out 0 1u Lser=100n Rser=10 Rpar=10", 1. / 30.),
    ] {
        for pin in 0..2 {
            let mut netlist = Netlist::parse(&format!(
                "measured terminal\nV1 in 0 1\nR1 in out 10\n{body}\n\
                 B1 measured 0 V=I({name})\n.end\n"
            ))
            .unwrap();
            netlist.add_terminal_current_probe(TerminalCurrentProbe {
                device: name.into(),
                terminal: pin,
                source_name: "VMETER".into(),
                node_name: "probe".into(),
            });
            let result = engine.run_dc_op(&netlist).unwrap();
            let sign = if pin == 0 { 1. } else { -1. };
            assert!(
                (result.branch_current_named("VMETER").unwrap() - sign * expected).abs() < 1e-9
            );
            assert!((result.try_voltage_named("measured").unwrap() - expected).abs() < 1e-9);
            assert!((result.branch_current_named(name).unwrap() - expected).abs() < 1e-9);
        }
    }
}

#[test]
fn an_authored_node_cannot_short_a_private_series_node() {
    let circuit =
        Netlist::parse("collision\nV1 a 0 1\nL1 a 0 1m Rser=10\nR1 L1#SER 0 1k\n.end\n").unwrap();
    let error = rspice_core::netlist::flatten_netlist(&circuit).unwrap_err();
    assert!(error.to_string().contains("L1#SER"), "{error}");
}

#[test]
fn capacitor_parasitics_match_explicit_copies() {
    compare_ac(
        &deck("lser.cir"),
        &deck("lser_actual.cir"),
        &[1e7, 2e7, 3e7],
    );
    let engine = Engine::default();
    let frequencies = [1e4, 1e6, 1e7];
    let circuit = |body: &str| {
        Netlist::parse(&format!(
            "ESR and ESL\nV1 in 0 DC 1 AC 1 PWL(0 1 1u 2 2u 2)\n\
             R1 in out 10\n{body}\n.end\n"
        ))
        .unwrap()
    };
    for copies in [1, 2] {
        let compact = circuit(&format!(
            ".subckt cell p params: n=1 rs=1 ls=1n\n\
             C1 p 0 1u Lser={{ls}} Rser={{rs}} Rpar=10 M={{n}}\n.ends\n\
             X1 out cell n={copies} rs=10 ls=100n"
        ));
        let mut network = String::new();
        for i in 1..=copies {
            network.push_str(&format!(
                "L{i} out a{i} 100n\nRs{i} a{i} p{i} 10\nRp{i} p{i} 0 10\nC{i} p{i} 0 1u\n"
            ));
        }
        let explicit = circuit(&network);
        let op = engine.run_dc_op(&compact).unwrap();
        let expected = 2. / (2. + copies as f64);
        assert!((op.try_voltage_named("out").unwrap() - expected).abs() < 1e-9);
        assert!((op.branch_current_named("V1").unwrap() + (1. - expected) / 10.).abs() < 1e-9);
        compare_ac(&compact, &explicit, &frequencies);
        let noise = |netlist| {
            let out = engine
                .build_circuit(netlist)
                .unwrap()
                .get_node_by_name("out")
                .unwrap();
            engine
                .run_noise(netlist, out, &frequencies, 300.15)
                .unwrap()
        };
        let reference = noise(&explicit);
        assert_eq!(reference.len(), frequencies.len());
        let actual = noise(&compact);
        assert_eq!(actual.len(), reference.len());
        for (a, b) in actual.iter().zip(reference) {
            assert!(b.output_noise_density > 0.);
            assert!((a.output_noise_density / b.output_noise_density - 1.).abs() < 1e-6);
        }
        let final_voltage = |netlist| {
            let tran = engine.run_tran(netlist, 2e-6, 1e-9).unwrap();
            *tran
                .try_voltage_waveform_named("out")
                .unwrap()
                .last()
                .unwrap()
        };
        assert!((final_voltage(&compact) - final_voltage(&explicit)).abs() < 1e-5);
    }
}

#[test]
fn multiplied_current_sweep() {
    check_sweep("dcm.cir", "a", &[0., 0.001, 0.002], &[0., 4., 8.]);
}

#[test]
fn multiplied_operating_point() {
    let op = Engine::default()
        .run_dc_op(&deck("dcmop.cir"))
        .expect("operating point");
    assert!((op.try_voltage_named("a").unwrap() - 8.).abs() < 1e-10);
}
