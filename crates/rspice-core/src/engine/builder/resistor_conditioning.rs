use crate::netlist::DcSweepSpec;
use crate::{Engine, Netlist, NoAbort, SimulationConfig, SpiceDialect};

fn close(value: f64, expected: f64) {
    assert!(
        (value / expected - 1.0).abs() < 1e-5,
        "{value} vs {expected}"
    );
}

#[test]
fn inter_port_links_preserve_weak_reflection_in_both_directions() {
    for (kind, z1, z2, r, value) in [
        ("V", 50., 50., 1e-7, "100n"),
        ("P", 31., 83., 1e-6, "1 AC=1u"),
    ] {
        let deck = Netlist::parse(&format!(
            "Series link\n{kind}1 a b 0 portnum=1 z0={z1}\n{kind}2 c d 0 portnum=2 z0={z2}\n\
             Rx a c {value}\nVd b d 0\nRg b 0 31\n.end",
        ))
        .unwrap();
        let run = Engine::default()
            .run_sp_over_grid_with_abort(&deck, &[1.], true, &NoAbort)
            .unwrap();
        let s = &run.scattering.data[0];
        let total = z1 + z2 + r;
        let t = 2. * f64::sqrt(z1 * z2) / total;
        assert!((s.get(1, 1) - (z2 + r - z1) / total).norm() < 1e-13);
        assert!((s.get(2, 2) - (z1 + r - z2) / total).norm() < 1e-13);
        assert!((s.get(1, 2) - t).norm() < 1e-13 && (s.get(2, 1) - t).norm() < 1e-13);
        let noise = run.port_noise.unwrap().two_port.unwrap()[0];
        assert!((noise.optimum_source_reflection - 1.0).norm() < 1e-6);
    }
}

#[test]
fn port_conditioning_does_not_add_controls_or_meter_unrelated_links() {
    let circuit = "Port leads\nV1 a b 0 portnum=1 z0=50\nV2 c d 0 portnum=2 z0=50\n\
                   Rx a c 1u\nVd b d 0\nRg b 0 31\n";
    let engine = Engine::default();
    for kind in ["F", "H"] {
        let deck = Netlist::parse(&format!("{circuit}{kind}1 y 0 rX 1\nRL y 0 200\n.end")).unwrap();
        let Err(error) = engine.build_circuit(&deck) else {
            panic!("RF conditioning enabled {kind}");
        };
        assert!(error.to_string().contains("control element not found"));
    }
    let deck = Netlist::parse(&format!("{circuit}Ry a b 1u\nRz a c 1\n.end")).unwrap();
    let built = engine.build_circuit(&deck).unwrap();
    assert!(built.get_branch_by_name("RX").is_some());
    assert!(built.get_branch_by_name("RY").is_none());
    assert!(built.get_branch_by_name("RZ").is_none());
}

#[test]
fn dc_parallel_leads_keep_the_common_voltage_of_a_weak_return() {
    let deck = Netlist::parse(
        "Parallel leads\nI1 0 out 1u\nR1 out x 1m\nR2 x a 1m\n\
         R3 out y 1m\nR4 y a 1m\nR5 a 0 1Meg\n.end",
    )
    .unwrap();
    let op = Engine::default().run_dc_op(&deck).unwrap();
    assert!((op.try_voltage_named("a").unwrap() - 1.).abs() < 1e-12);
    assert!((op.try_voltage_named("out").unwrap() - 1.000_000_001).abs() < 1e-12);
}

#[test]
fn parallel_leads_share_one_weak_load_but_held_fanout_does_not() {
    let engine = Engine::default();
    let links = (1..=8)
        .map(|i| format!("R{i} out a 1m\n"))
        .collect::<String>();
    for (load, current) in [
        ("R0 a 0 4.1Meg", 1e-6),
        ("V1 a 0 4.1", 1e-6),
        (".options RSHUNT=4.1Meg", 1e-6 / (2. + 1e-3 / (8. * 4.1e6))),
        (
            ".options GSHUNT=2.4390243902439024e-7",
            1e-6 / (2. + 1e-3 / (8. * 4.1e6)),
        ),
    ] {
        let deck =
            Netlist::parse(&format!("Shared load\nI1 0 out 1u\n{links}{load}\n.end")).unwrap();
        let op = engine.run_dc_op(&deck).unwrap();
        let first = op.try_dc_observable_named("I(R1)").unwrap();
        assert!((first * 8. / current - 1.).abs() < 1e-10, "{load}: {first}");
    }
    let separate = (1..=8)
        .map(|i| format!("R{i} a n{i} 1m\nI{i} n{i} 0 1u\n"))
        .collect::<String>();
    for shunt in ["", ".options RSHUNT=4.1Meg"] {
        let deck = Netlist::parse(&format!(
            "Separate loads\nV1 a 0 4.1\n{separate}{shunt}\n.end"
        ))
        .unwrap();
        assert!(
            engine
                .build_circuit(&deck)
                .unwrap()
                .resistor_branches
                .is_empty()
        );
    }
}

#[test]
fn a_shared_current_reaches_the_middle_of_each_path() {
    let links = (1..=3)
        .map(|i| format!("RA{i} out m{i} 2m\nR{i} m{i} n{i} 2m\nRB{i} n{i} a 2m\n"))
        .collect::<String>();
    let deck = Netlist::parse(&format!(
        "Shared current\nI1 0 out 1u AC 1u\nR0 a 0 4.1Meg\n{links}\
        RW out a 4.1Meg\nV2 va 0 4.1 AC 4.1\nRX va xb 2m\nI2 xb 0 1u AC 1u\n.end"
    ))
    .unwrap();
    let engine = Engine::default();
    let dc = engine.run_dc_op(&deck).unwrap();
    let ac = engine.run_ac(&deck, &[1e3]).unwrap().remove(0);
    let expected = 1e-6 / (3. + 6e-3 / 4.1e6);
    assert!((dc.try_dc_observable_named("I(R1)").unwrap() / expected - 1.).abs() < 1e-10);
    let branch = |name: &str| ac.branch_names.iter().position(|s| s == name);
    assert!((ac.currents[branch("R1").unwrap()] / expected - 1.).norm() < 1e-10);
    assert!(branch("RX").is_none() && branch("RW").is_none());
}

#[test]
fn parallel_ac_links_use_their_small_signal_conductance() {
    let links = (1..=8)
        .map(|i| format!("R{i} out a 10 AC=1m\n"))
        .collect::<String>();
    let deck = Netlist::parse(&format!(
        "AC sharing\nV1 a 0 0 AC 4.1\nI1 0 out 0 AC 1u\n\
        Rweak out a 1Meg\n{links}.end"
    ))
    .unwrap();
    let ac = Engine::default().run_ac(&deck, &[1e3]).unwrap().remove(0);
    let find = |name: &str| ac.branch_names.iter().position(|s| s == name);
    assert!(find("RWEAK").is_none());
    let current = ac.currents[find("R1").unwrap()];
    assert!((current / (1e-6 / (8. + 1e-9)) - 1.).norm() < 1e-10);
}

#[test]
fn diagonal_resolution_depends_on_local_ratio_and_hits_both_ends() {
    let engine = Engine::default();
    for (load, link, promoted) in [
        (1e4, 1e-4, false),
        (1e4, 1e-6, true),
        (1e8, 1e-9, true),
        (1e-4, 1e-21, true),
        (1e12, 1e-3, true),
    ] {
        for reverse in [false, true] {
            let cards = if reverse {
                format!("R3 b 0 {load:e}\nR2 b a {link:e}\nR1 vin a {load:e}\nV1 vin 0 12 AC 1")
            } else {
                format!("V1 vin 0 12 AC 1\nR1 vin a {load:e}\nR2 a b {link:e}\nR3 b 0 {load:e}")
            };
            let deck = Netlist::parse(&format!("divider\n{cards}\n.end\n")).unwrap();
            let circuit = engine.build_circuit(&deck).unwrap();
            assert_eq!(circuit.resistor_branches.len(), usize::from(promoted));
            assert_eq!(circuit.get_branch_by_name("V1"), Some(1));
            let op = engine.run_dc_op(&deck).unwrap();
            let ac = engine.run_ac(&deck, &[1e3]).unwrap().remove(0);
            // Check original element currents and both weak KCL equations,
            // even when Va and Vb round to exactly the same voltage.
            let current = 12.0 / (2.0 * load + link);
            close(-op.branch_current_named("V1").unwrap(), current);
            close((12.0 - op.try_voltage_named("A").unwrap()) / load, current);
            close(op.try_voltage_named("B").unwrap() / load, current);
            if promoted {
                let sign = if reverse { -1. } else { 1. };
                close(op.try_dc_observable_named("I(R2)").unwrap(), sign * current);
                let i = ac
                    .branch_names
                    .iter()
                    .position(|name| name == "R2")
                    .unwrap();
                close(ac.currents[i].re, sign * current / 12.);
            }
            let a = ac.node_names.iter().position(|name| name == "A").unwrap();
            close(ac.voltages[a].re, (load + link) / (2. * load + link));
            assert!(ac.voltages[a].im.abs() < 1e-12);
        }
    }
}

#[test]
fn a_single_link_preserves_the_global_shunt_current_in_dc_and_ac() {
    let engine = Engine::default();
    for (link, shunt) in [(1e-9, 1e8), (1e-3, 1e12)] {
        let deck = Netlist::parse(&format!(
            "global shunt\nV1 vin 0 12 AC 1\nR1 vin a {link:e}\n\
             .options rshunt={shunt:e}\n.save I(R1) V(a) I(V1)\n.end\n"
        ))
        .unwrap();
        let dc = engine.run_dc_op(&deck).unwrap();
        let ac = engine.run_ac(&deck, &[1e3]).unwrap().remove(0);
        let through_link = 1. / (link + shunt);
        let drawn = through_link + 1. / shunt;
        for (name, current) in [("R1", through_link), ("V1", -drawn)] {
            close(dc.branch_current_named(name).unwrap(), 12. * current);
            let branch = ac.branch_names.iter().position(|n| n == name).unwrap();
            close(ac.currents[branch].re, current);
        }
    }
}

#[test]
fn gshunt_alone_only_conditions_the_dc_conductance() {
    let deck = Netlist::parse(
        "DC shunt\nV1 vin 0 12 AC 1\nR1 vin a 1n AC=1k\nR2 vin b 1k AC=1n\n\
         .options gshunt=1e-8\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let circuit = engine.build_circuit(&deck).unwrap();
    assert_eq!(circuit.resistor_branches.names, ["R1"]);
    let dc = engine.run_dc_op(&deck).unwrap();
    close(dc.branch_current_named("R1").unwrap(), 12e-8);
}

#[test]
fn weak_independent_loads_preserve_both_branch_currents() {
    let engine = Engine::default();
    for (link, load) in [(1e-9, 1e-9), (1e-3, 1e-12), (1e-3, -1e-9)] {
        let deck = Netlist::parse(&format!(
            "current load\nV1 vin 0 12\nR1 vin a {link:e}\nI1 a 0 {load:e}\n\
             .save I(R1) V(a) I(V1)\n.end\n"
        ))
        .unwrap();
        let dc = engine.run_dc_op(&deck).unwrap();
        close(dc.branch_current_named("R1").unwrap(), load);
        close(dc.branch_current_named("V1").unwrap(), -load);
        close(dc.try_voltage_named("A").unwrap(), 12. - link * load);
    }
}

#[test]
fn a_weak_ac_load_reaches_only_the_links_before_the_held_node() {
    let deck = Netlist::parse(
        "current load\nV1 vin 0 12 AC 1\nI1 a 0 1m AC 1n\n\
         R1 vin b 1 AC=1m\nR2 b a 1 AC=1m\nR3 vin c 1 AC=1m\nI2 c 0 1m AC 1m\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let circuit = engine.build_circuit(&deck).unwrap();
    assert_eq!(circuit.resistor_branches.names, ["R1", "R2"]);
    let ac = engine.run_ac(&deck, &[1e3]).unwrap().remove(0);
    for name in ["R1", "R2"] {
        let branch = ac.branch_names.iter().position(|n| n == name).unwrap();
        close(ac.currents[branch].re, 1e-9);
    }
}

#[test]
fn fast_source_sweeps_condition_once_for_the_whole_range() {
    let engine = Engine::default();
    for (drives, source, points) in [
        ("V1 vin 0 0\nI1 a 0 1n", "v1", vec![0., 12., -1.]),
        (
            "V1 vin 0 12\nI1 a 0 DC 0 M=1e-6",
            "i1",
            vec![10., 1e-3, -10.],
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "swept drives\n{drives}\nR1 vin a 1m\n.save I(R1) I(V1)\n.end\n"
        ))
        .unwrap();
        let results = engine
            .run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
                &deck,
                source,
                &DcSweepSpec::list(points),
                None,
                &NoAbort,
            )
            .unwrap();
        assert_eq!(results.len(), 3);
        for point in results {
            let load = if source == "i1" {
                point.sweep_value * 1e-6
            } else {
                1e-9
            };
            close(point.result.try_dc_observable_named("I(R1)").unwrap(), load);
            close(point.result.branch_current_named("V1").unwrap(), -load);
        }
    }
}

#[test]
fn zero_sweep_points_use_the_absolute_current_budget() {
    for (link, promoted) in [("1n", true), ("1k", false)] {
        let deck = Netlist::parse(&format!(
            "zero load\nV1 vin 0 12\nR1 vin a {link}\nI1 a 0 0\n.end\n"
        ))
        .unwrap();
        let results = Engine::default()
            .run_dc_sweep(&deck, "I1", 0., 1., 1.)
            .unwrap();
        let zero = &results[0].1;
        assert_eq!(zero.branch_current_named("R1").is_some(), promoted);
        assert!(zero.branch_current_named("V1").unwrap().abs() < 1e-12);
    }
}

#[test]
fn an_open_link_has_zero_current_with_or_without_an_explicit_zero_load() {
    for load in ["", "I1 a 0 0"] {
        let deck = Netlist::parse(&format!(
            "open terminal\nV1 vin 0 12\nR1 vin a 1n\n{load}\n.save I(R1) I(V1)\n.end\n"
        ))
        .unwrap();
        let dc = Engine::default().run_dc_op(&deck).unwrap();
        for name in ["R1", "V1"] {
            assert!(dc.branch_current_named(name).unwrap().abs() < 1e-12);
        }
    }
}

#[test]
fn time_varying_drives_use_levels_beyond_the_operating_point() {
    let engine = Engine::default();
    for drives in [
        "V1 vin 0 PULSE(0 12 1u 1u 1u 5u 10u)\nI1 a 0 1n",
        "V1 vin 0 12\nI1 a 0 SIN(0 1n 1k)",
        "V1 vin 0 12\nI1 a 0 DC 0 PWL(0 0 1u 1n 2u 0)",
    ] {
        for (link, promoted) in [("1m", true), ("1k", false)] {
            let deck = Netlist::parse(&format!(
                "transient levels\n{drives}\nR1 vin a {link}\n.tran 100n 4u\n.end\n"
            ))
            .unwrap();
            let circuit = engine.build_circuit(&deck).unwrap();
            assert_eq!(
                circuit.resistor_branches.len(),
                usize::from(promoted),
                "{drives} at {link}"
            );
        }
    }
}

#[test]
fn interior_links_carry_the_same_current_after_end_links_are_promoted() {
    let deck = Netlist::parse(
        "three strong links\nV1 vin 0 12 AC 1\nR1 vin a 100Meg\n\
         R2b b x 1n\nR2a a b 1n\nR2c x y 1n\nR3 y 0 100Meg\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let dc = engine.run_dc_op(&deck).unwrap();
    let ac = engine.run_ac(&deck, &[1e3]).unwrap().remove(0);
    for name in ["R2A", "R2B", "R2C"] {
        close(dc.branch_current_named(name).unwrap(), 6e-8);
        let branch = ac.branch_names.iter().position(|n| n == name).unwrap();
        close(ac.currents[branch].re, 5e-9);
    }
    for node in ["A", "B", "X", "Y"] {
        close(dc.try_voltage_named(node).unwrap(), 6.);
    }
}

#[test]
fn one_sided_link_preserves_current_in_saved_fast_and_rebuilt_sweeps() {
    let deck = Netlist::parse(
        "one weak load\nV1 vin 0 12\nR2 vin b 1n\nR3 b 0 100Meg\n.save I(R2) V(b)\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let points = engine
        .run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
            &deck,
            "V1",
            &DcSweepSpec::linear(1., 3., 1.),
            None,
            &NoAbort,
        )
        .unwrap();
    assert_eq!(points.len(), 3);
    for point in points {
        close(
            point.result.try_dc_observable_named("I(R2)").unwrap(),
            point.sweep_value / 1e8,
        );
    }
    // A numeric resistor sweep can change the matrix size between points.
    // The output schema must be independent of the direction of the sweep.
    for (start, stop, step) in [(0.001, 2.001, 1.), (2.001, 0.001, -1.)] {
        let points = engine
            .run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
                &deck,
                "R2",
                &DcSweepSpec::linear(start, stop, step),
                None,
                &NoAbort,
            )
            .unwrap();
        assert_eq!(points.len(), 3);
        for point in points {
            let resistance = point.sweep_value;
            let standalone = Netlist::parse(&format!(
                "standalone\nV1 vin 0 12\nR2 vin b {resistance:e}\nR3 b 0 100Meg\n.end\n"
            ))
            .unwrap();
            let op = engine.run_dc_op(&standalone).unwrap();
            assert_eq!(point.result.branch_names, ["V1", "R2"]);
            let current = point.result.branch_current_named("R2").unwrap();
            close(current, 12. / (1e8 + resistance));
            close(current, op.try_dc_observable_named("I(R2)").unwrap());
            close(
                point.result.try_voltage_named("B").unwrap(),
                op.try_voltage_named("B").unwrap(),
            );
        }
    }
}

#[test]
fn ac_only_risk_preserves_dc_model_noise_and_sensitivity() {
    let deck = Netlist::parse(
        "AC-only contrast\n.param rv=1k\nV1 in 0 12 AC 1\nR1 in a {rv} AC=1e12\n\
         R2 a b 1k AC=1m\nR3 b 0 1k AC=1e12\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let circuit = engine.build_circuit(&deck).unwrap();
    assert_eq!(circuit.resistor_branches.names, ["R2"]);
    close(circuit.resistor_branches.resistances[0], 1000.);
    close(circuit.resistor_branches.small_signal_resistances[0], 1e-3);
    close(
        engine
            .run_dc_op(&deck)
            .unwrap()
            .try_voltage_named("A")
            .unwrap(),
        8.,
    );
    let node = circuit.get_node_by_name("A").unwrap();
    close(
        engine
            .run_sensitivity(&deck, node, "rv", 1e3, None)
            .unwrap(),
        -8. / 3000.,
    );
    let noise = engine.run_noise(&deck, node, &[1e3], 300.).unwrap();
    close(
        noise[0].output_noise_density,
        4. * crate::constants::K_BOLTZMANN * 300. * 5e11,
    );
}

#[test]
fn conditioning_preserves_device_metadata_and_xyce_load_order() {
    let deck = Netlist::parse(
        "contrast\nV1 in 0 12\nR1 in a 100Meg DTEMP=11\n\
         R2 a b 2n RMOD M=2 TEMP=37 NOISY=0\n\
         R3 b 0 100Meg TEMP=83\nV2 far 0 1\nR4 far 0 1n\n\
         .model RMOD R (KF=2e-12 AF=1.3 EF=0.8 TNOM=27)\n.end\n",
    )
    .unwrap();
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Xyce] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let circuit = engine.build_circuit(&deck).unwrap();
        assert_eq!(circuit.get_branch_by_name("V2"), Some(2));
        assert_eq!(circuit.resistors.names, ["R1", "R3", "R4"]);
        assert_eq!(circuit.resistors.noise_temperature_offsets[0], 11.);
        assert!(circuit.resistor_absolute_noise_temperature(1).is_some());
        let b = &circuit.resistor_branches;
        assert_eq!(b.names, ["R2"]);
        assert!(b.absolute_noise_temperatures[0].is_some());
        assert!(!b.noisy[0]);
        assert!(b.flicker[0].is_some());
        close(b.reported_resistances[0], 2e-9);
        close(b.resistances[0], 1e-9);
    }
}

#[test]
fn unrelated_values_do_not_add_unknowns_and_genuine_singularities_still_fail() {
    let deck = Netlist::parse(
        "separate dividers\nV1 in 0 12\nR1 in a 1n\nR2 a 0 1n\n\
         V2 far 0 2\nR3 far x 100Meg\nR4 x 0 100Meg\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    assert!(
        engine
            .build_circuit(&deck)
            .unwrap()
            .resistor_branches
            .is_empty()
    );
    let singular = Netlist::parse(
        "inconsistent ideal loop\nV1 in 0 12\nV2 in 0 1\n\
         R1 in a 100Meg\nR2 a b 1n\nR3 b 0 100Meg\n.end\n",
    )
    .unwrap();
    assert!(engine.run_dc_op(&singular).is_err());
    let mut config = SimulationConfig::default();
    config.resource_limits.max_matrix_unknowns = 5;
    let limited = Engine::new(config).build_circuit(&singular).unwrap_err();
    assert!(
        matches!(limited, crate::SimulationError::ResourceLimit(_)),
        "{limited}"
    );
}

#[test]
fn a_node_an_ideal_source_holds_to_ground_ends_a_weak_chain() {
    // Op-amp macro-models hang 1T resistors on a mid-supply node an E source
    // drives, beside 1 ohm and 1 mOhm clamp links. The source supplies those
    // links whatever current they carry, so the hub's weak shunt promotes
    // none of them, and the weak current R2 brings to the hub ends there.
    let deck = Netlist::parse(
        "held hub\nV1 vin 0 DC 1 AC 1\nE1 hub 0 vin 0 0.5\nRW hub 0 1T\n\
         RL1 x hub 1\nRL2 y x 1m\nC1 hub y 1f\nR1 vin a 100Meg\nR2 a hub 1n\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let circuit = engine.build_circuit(&deck).unwrap();
    assert_eq!(circuit.resistor_branches.names, ["R2"]);
    let op = engine.run_dc_op(&deck).unwrap();
    close(op.try_dc_observable_named("I(R2)").unwrap(), 5e-9);
    let ac = engine.run_ac(&deck, &[1e3]).unwrap().remove(0);
    let i = ac
        .branch_names
        .iter()
        .position(|name| name == "R2")
        .unwrap();
    close(ac.currents[i].re, 5e-9);
    for node in ["X", "Y"] {
        let n = ac.node_names.iter().position(|name| name == node).unwrap();
        close(ac.voltages[n].re, 0.5);
    }
}
