//! Terminal meters preserve authored hierarchy, total current, and replay identity.
use rspice_core::netlist::{SaveSignal, TerminalCurrentProbe};
use rspice_core::{Engine, Netlist, SimulationConfig};

fn probe(device: &str, terminal: usize) -> TerminalCurrentProbe {
    TerminalCurrentProbe {
        device: device.into(),
        terminal,
        source_name: "VMETER".into(),
        node_name: "meter_private".into(),
    }
}

#[test]
fn passive_value_expressions_read_the_total_winding_current() {
    let engine = Engine::new(SimulationConfig::default());
    for observer in ["", "Bobserver z 0 V=I(L1)\nRz z 0 1k\n"] {
        // At 1 V the winding and its parallel resistor each draw 1 mA.
        let deck = format!("Passive current reader\nL1 a 0 1m rser=1k rpar=1k\n{observer}");
        let resistor = Netlist::parse(&format!(
            "{deck}V1 a 0 1\nV2 out 0 DC 1 AC 1\nR1 out 0 R={{1k*(1+1000*I(L1))}}\n.end\n"
        ))
        .unwrap();
        let dc = engine.run_dc_op(&resistor).unwrap();
        let current = dc.branch_current_named("V2").unwrap();
        assert!((current + 1.0 / 3000.0).abs() < 1e-10, "{current}");

        let capacitor = Netlist::parse(&format!(
            "{deck}V1 a 0 1\nV2 out 0 DC 1 AC 1\nC1 out 0 C={{1u*(1+1000*I(L1))}}\n.end\n"
        ))
        .unwrap();
        let result = engine.run_ac(&capacitor, &[1000.0]).unwrap();
        let point = &result[0];
        let index = point.branch_names.iter().position(|s| s == "V2").unwrap();
        let current = point.currents[index].im;
        assert!(
            (current + std::f64::consts::TAU * 1000.0 * 3e-6).abs() < 1e-10,
            "{current}"
        );

        let ac_resistor = Netlist::parse(&format!(
            "{deck}V1 a 0 DC 1 AC 1\nI2 0 out 1m\nR1 out 0 R={{1k*(1+1000*I(L1))}}\n.end\n"
        ))
        .unwrap();
        let result = engine.run_ac(&ac_resistor, &[1.0]).unwrap();
        let point = &result[0];
        let index = point
            .node_names
            .iter()
            .position(|s| s.eq_ignore_ascii_case("out"))
            .unwrap();
        let output = point.voltages[index].re;
        assert!((output - 2.0).abs() < 1e-8, "{output}");
    }
}

#[test]
fn branchless_meter_nodes_are_exempt_from_global_shunts() {
    let engine = Engine::new(SimulationConfig::default());
    for observer in ["", "Bobserver z 0 V=I(I1)\nRz z 0 1k\n"] {
        for option in ["rshunt=1k", "gshunt=0.001"] {
            let deck = Netlist::parse(&format!(
                "Shunt\nV1 a 0 1\nI1 a 0 1m\n{observer}.options {option}\n.end\n"
            ))
            .unwrap();
            let dc = engine.run_dc_op(&deck).unwrap();
            let supply = dc.branch_current_named("V1").unwrap();
            assert!((supply + 2e-3).abs() < 1e-10, "{option}: {supply}");
            if !observer.is_empty() {
                let measured = dc.try_voltage_named("z").unwrap();
                assert!((measured - 1e-3).abs() < 1e-10, "{option}: {measured}");
            }
        }
        let deck = Netlist::parse(&format!(
            "Shunt\nV1 a 0 AC 1\nI1 a 0 AC 1m\n{observer}.options cshunt=1n\n.end\n"
        ))
        .unwrap();
        let ac = engine.run_ac(&deck, &[1e6]).unwrap();
        let point = &ac[0];
        let index = point.branch_names.iter().position(|s| s == "V1").unwrap();
        let current = point.currents[index];
        assert!((current.re + 1e-3).abs() < 1e-10, "{current}");
        assert!(
            (current.im + std::f64::consts::TAU * 1e-3).abs() < 1e-10,
            "{current}"
        );
    }
}

#[test]
fn promoted_switches_keep_their_physical_rows_when_metered() {
    let engine = Engine::new(SimulationConfig::default());
    for (name, switch) in [
        ("S1", "S1 a x a 0 sm\n.model sm SW(ron=10m roff=1T vt=0.5)"),
        (
            "W1",
            "W1 a x Vgate sm\nVgate ctrl 0 0\nIgate 0 ctrl 1m\n.model sm CSW(ron=10m roff=1T it=0.5m)",
        ),
    ] {
        for observe in [false, true] {
            let observer = if observe {
                format!("Bobserver z 0 V=I({name})\nRz z 0 1k\n")
            } else {
                String::new()
            };
            let deck = Netlist::parse(&format!(
                "High contrast switch\nV1 a 0 1\n{switch}\nR1 x 0 100meg\n{observer}.end\n"
            ))
            .unwrap();
            let dc = engine.run_dc_op(&deck).unwrap();
            let output = dc.try_voltage_named("x").unwrap();
            assert!(
                (output - 1e8 / (1e8 + 0.01)).abs() < 1e-9,
                "{name}: {output}"
            );
            let current = dc.branch_current_named("V1").unwrap();
            assert!((current + output / 1e8).abs() < 1e-12, "{name}: {current}");
            if observe {
                let measured = dc.try_voltage_named("z").unwrap();
                assert!(
                    (measured - output / 1e8).abs() < 1e-12,
                    "{name}: {measured}"
                );
            }
        }
    }
}

#[test]
fn switch_lead_sign_is_independent_of_expression_readers() {
    let engine = Engine::new(SimulationConfig::default());
    let expected = 1.0 / 1001.0;
    for (profile, sign) in [("rspice", 1.0), ("ltspice", -1.0)] {
        for observer in ["", "Bobserver z 0 V=I(S1)\nRz z 0 1k\n"] {
            let deck = Netlist::parse(&format!(
                "Switch orientation\n.options rspice_dialect={profile}\n\
                 V1 a 0 DC 1 AC 1\nS1 a x a 0 sm\n.model sm SW(ron=1 roff=1meg vt=.5)\n\
                 R1 x 0 1k\n{observer}.save I(S1) V(x) I(V1)\n.tran 1u 2u\n.end\n"
            ))
            .unwrap();
            let tran = engine.run_tran(&deck, 2e-6, 1e-6).unwrap();
            let current = tran.try_branch_current_waveform_named("S1").unwrap();
            let voltage = tran.try_voltage_waveform_named("x").unwrap();
            for (&i, &v) in current.iter().zip(voltage.iter()) {
                assert!((i - expected).abs() < 1e-10, "{profile}: {i}");
                assert!(((1.0 - v) * i - expected * expected).abs() < 1e-12);
            }
            if !observer.is_empty() {
                let dc = engine.run_dc_op(&deck).unwrap();
                let observed = dc.try_voltage_named("z").unwrap();
                assert!(
                    (observed - sign * expected).abs() < 1e-10,
                    "{profile}: {observed}"
                );
                let ac = engine.run_ac(&deck, &[1e3]).unwrap();
                let point = &ac[0];
                let index = point.branch_names.iter().position(|s| s == "S1").unwrap();
                let current = point.currents[index];
                assert!(
                    (current.re - expected).abs() < 1e-10,
                    "{profile}: {current}"
                );
            }
        }
    }
}

#[test]
fn terminal_current_probes_preserve_hierarchy_replay_and_checkpoint_identity() {
    let original = Netlist::parse("Terminal meter\n.param RR=1k\nV1 in 0 PWL(0 0 1n 0 5n 1)\nX1 in out CELL\nC1 out 0 1p\n.subckt CELL a b\nR1 a b {RR}\n.ends CELL\n.options RSHUNT=10k CSHUNT=1p\n.end\n").unwrap();
    let flat = rspice_core::netlist::flatten_netlist_with_models(&original).unwrap();
    let target = &flat
        .elements
        .iter()
        .find(|e| e.name.ends_with("R1"))
        .unwrap()
        .name;
    let mut metered = original.clone();
    metered.options.topology_supernode = Some(true);
    metered.add_terminal_current_probe(probe(target, 0));
    let (mut replayed, applied) =
        Engine::create_perturbed_netlist_multi(&metered, &[("RR".into(), 2000.0)]).unwrap();
    assert!(applied > 0);
    replayed.saves.signals = vec![
        SaveSignal::Voltage("in".into()),
        SaveSignal::Voltage("out".into()),
        SaveSignal::Current("VMETER".into()),
    ];
    let engine = Engine::new(SimulationConfig::default());
    let (result, checkpoint) = engine
        .run_tran_checkpointed_with_abort(&replayed, 6e-9, 0.1e-9, &rspice_core::NoAbort)
        .unwrap();
    let checkpoint = checkpoint.into_checkpoint().unwrap();
    let current = result.try_branch_current_waveform_named("VMETER").unwrap();
    let input = result.try_voltage_waveform_named("in").unwrap();
    let output = result.try_voltage_waveform_named("out").unwrap();
    assert!(current.iter().any(|i| *i > 1e-5));
    for index in 0..result.time.len() {
        let expected = (input[index] - output[index]) / 2000.0;
        assert!((current[index] - expected).abs() < 1e-10);
    }
    engine
        .run_tran_resume_with_abort(&replayed, &checkpoint, 7e-9, 0.1e-9, &rspice_core::NoAbort)
        .unwrap();
    let (mut other, _) =
        Engine::create_perturbed_netlist_multi(&original, &[("RR".into(), 2000.0)]).unwrap();
    other.options.topology_supernode = Some(true);
    other.saves = replayed.saves.clone();
    other.add_terminal_current_probe(probe(target, 1));
    let error = engine
        .run_tran_resume_with_abort(&other, &checkpoint, 7e-9, 0.1e-9, &rspice_core::NoAbort)
        .unwrap_err();
    assert!(error.to_string().contains("different netlist"), "{error}");
}

#[test]
fn terminal_current_probes_reject_collisions_missing_pins_and_resource_overflow() {
    let original = Netlist::parse("Probe validation\nV1 n 0 1\nR1 n 0 1k\n.end\n").unwrap();
    let engine = Engine::new(SimulationConfig::default());
    for invalid in [
        probe("missing", 0),
        probe("R1", 2),
        TerminalCurrentProbe {
            source_name: "v1".into(),
            ..probe("R1", 0)
        },
        TerminalCurrentProbe {
            node_name: "n".into(),
            ..probe("R1", 0)
        },
        TerminalCurrentProbe {
            node_name: "GND".into(),
            ..probe("R1", 0)
        },
    ] {
        let mut netlist = original.clone();
        netlist.add_terminal_current_probe(invalid);
        assert!(
            engine
                .run_dc_op(&netlist)
                .unwrap_err()
                .to_string()
                .contains("Terminal current probe")
        );
    }
    let mut limited = SimulationConfig::default();
    limited.resource_limits.max_flattened_elements = 2;
    let mut netlist = original;
    netlist.add_terminal_current_probe(probe("R1", 0));
    assert!(matches!(
        Engine::new(limited).run_dc_op(&netlist),
        Err(rspice_core::engine::SimulationError::ResourceLimit(_))
    ));
}

#[test]
fn series_helpers_keep_shunts_outside_the_terminal_meter() {
    let engine = Engine::default();
    let omega = std::f64::consts::TAU;
    for (name, device, bias, reactance) in [
        (
            "C1",
            "C1 out 0 1m Rser=50 Lser=12",
            0.,
            12. * omega - 1e3 / omega,
        ),
        ("L1", "L1 out 0 12 Rser=50", 0.002, 12. * omega),
    ] {
        for option in ["RSHUNT=100", "GSHUNT=.01", "CSHUNT=.001"] {
            let mut netlist = Netlist::parse(&format!(
                "Series shunts\nV1 out 0 .1 AC 1\n{device}\n.options {option}\n.end"
            ))
            .unwrap();
            netlist.add_terminal_current_probe(probe(name, 0));
            let op = engine.run_dc_op(&netlist).unwrap();
            let dc = op.branch_current_named("VMETER").unwrap();
            assert!((dc - bias).abs() < 1e-12, "{device} {option}");
            let ac = engine.run_ac(&netlist, &[1.]).unwrap();
            let meter = ac[0]
                .branch_names
                .iter()
                .position(|name| name == "VMETER")
                .unwrap();
            let drop = ac[0].currents[meter] * rspice_core::Complex64::new(50., reactance);
            assert!((drop - 1.).norm() < 1e-11, "{device} {option}");
        }
    }
}

#[test]
fn terminal_current_probes_keep_shunt_ownership_when_ground_is_inferred() {
    let mut netlist =
        Netlist::parse("Implicit reference\nV1 p n 1\nR1 p n 1k\n.options RSHUNT=10k\n.end\n")
            .unwrap();
    // The first source's negative terminal becomes the implicit reference.
    // The reference must remain at the authored terminal, outside the meter;
    // otherwise physical shunt return current would bypass the measured pin.
    netlist.add_terminal_current_probe(probe("V1", 1));
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .unwrap();
    let measured = result.branch_current_named("VMETER").unwrap();
    assert!((measured - 1.1e-3).abs() < 1e-10, "{measured}");
}

#[test]
fn terminal_current_probes_preserve_vbic_substrate_bias_and_step_acceptance() {
    let original = Netlist::parse(
        "Substrate meters\nVc c 0 1.5\nVb b 0 0.65\nVs sub 0 -0.2\n\
         QG c b 0 sub GP\nQV c b 0 sub VB\nQ3 c b 0 GP\n\
         .model GP NPN IS=1e-14 BF=100\n\
         .model VB NPN LEVEL=4 IS=1e-16 BF=100\n.end\n",
    )
    .unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let reference = engine.run_tran(&original, 1e-9, 1e-10).unwrap();
    let mut metered = original;
    for device in ["QG", "QV"] {
        metered.add_terminal_current_probe(TerminalCurrentProbe {
            device: device.into(),
            terminal: 3,
            source_name: format!("VMETER_{device}"),
            node_name: format!("meter_{device}"),
        });
    }
    let result = engine.run_tran(&metered, 1e-9, 1e-10).unwrap();
    assert_eq!(
        result.time, reference.time,
        "ideal meters must not trigger timestep recovery"
    );
    assert_eq!(engine.convergence_quality().timestep_reductions, 0);
    for source in ["Vc", "Vb", "Vs"] {
        let expected = reference.try_branch_current_waveform_named(source).unwrap();
        let measured = result.try_branch_current_waveform_named(source).unwrap();
        for (actual, expected) in measured.iter().zip(expected.iter()) {
            assert!((actual - expected).abs() < 1e-12 + expected.abs() * 1e-7);
        }
    }
    let substrate_source = result.try_branch_current_waveform_named("Vs").unwrap();
    let gp = result
        .try_branch_current_waveform_named("VMETER_QG")
        .unwrap();
    let vbic = result
        .try_branch_current_waveform_named("VMETER_QV")
        .unwrap();
    for index in 0..result.time.len() {
        assert!((substrate_source[index] + gp[index] + vbic[index]).abs() < 1e-12);
    }
}
