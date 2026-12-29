use rspice_core::{Engine, Netlist};

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= expected.abs() * 1e-8,
        "{actual:e} vs {expected:e}"
    );
}

#[test]
fn behavioral_resistor_ac_replaces_direct_conductance_and_retains_control_partials() {
    let engine = Engine::default();
    for (drive, control, options, bias, response) in [
        (1., 0., "AC=100", 1., 100.),
        (0., 1., "AC=100", 1., 0.1),
        (0., 1., "AC=100 SCALE=2 M=4", 0.5, 0.05),
        (0., 1., "", 1., 1.),
    ] {
        let deck = Netlist::parse(&format!(
            "ac resistor\n\
             I1 0 out DC 1m AC {drive}\n\
             Vbias control 0 1 AC {control}\n\
             R1 out 0 {{1000*V(control)}} {options}\n.end\n"
        ))
        .unwrap();
        close(
            engine
                .run_dc_op(&deck)
                .unwrap()
                .try_voltage_named("out")
                .unwrap(),
            bias,
        );
        for point in engine.run_ac(&deck, &[1., 2.]).unwrap() {
            let index = point.node_names.iter().position(|n| n == "OUT").unwrap();
            close(point.voltages[index].re, response);
            close(point.voltages[index].im, 0.);
        }
    }
    let invalid =
        Netlist::parse("invalid AC\nV1 control 0 1\nR1 out 0 {1k*V(control)} AC=0\n.end\n")
            .unwrap();
    let err = engine
        .build_circuit(&invalid)
        .expect_err("invalid override")
        .to_string();
    assert!(err.contains("R1") && err.contains("AC"), "{err}");
}

#[test]
fn resistor_instance_scaling_retains_the_product_until_division_by_m() {
    let engine = Engine::default();
    // R * SCALE overflows, underflows or rounds to a subnormal before
    // division by M. Every final resistance is in the normal range.
    for (card, load, dc, ac) in [
        ("1e157 AC=3e157 SCALE=1e154 M=1e308", "1k", 0.5, 0.25),
        ("1e157 AC=3e157 SCALE=1e154 M=-1e308", "2k", 2., -2.),
        ("1e-160 AC=3e-160 SCALE=1e-170 M=1e-300", "1e-30", 0.5, 0.25),
        ("1e-160 AC=3e-160 SCALE=1e-160 M=1e-300", "1e-20", 0.5, 0.25),
    ] {
        let mut deck = Netlist::parse(&format!(
            "Divider\nV1 in 0 1 AC 1\nRwire in a 0\nR1 a b {card}\nR2 b 0 {load}\n.end"
        ))
        .unwrap();
        deck.options.topology_supernode = Some(true);
        deck.options.device_zero_resistance_tol = Some(0.);
        close(
            engine
                .run_dc_op(&deck)
                .unwrap()
                .try_voltage_named("b")
                .unwrap(),
            dc,
        );
        let response = engine.run_ac(&deck, &[1e3]).unwrap().remove(0);
        let index = response.node_names.iter().position(|n| n == "B").unwrap();
        close(response.voltages[index].re, ac);
    }
}

#[test]
fn dc_sensitivity_ignores_resistor_ac_overrides() {
    let engine = Engine::default();
    // At V(a) = 1 V the divider has two 1 kΩ arms. With R1 = 1k * V(a)
    // its output is V(a)/(1 + V(a)), so its slope falls from 1/2 to 1/4.
    for (r1, slope, ac_gain) in [
        ("1k AC=3k", 0.5, 0.25),
        ("1k AC=0", 0.5, 1.0),
        ("{1k*V(a)} AC=3k", 0.25, -0.125),
    ] {
        let deck = Netlist::parse(&format!(
            "divider\nV1 a 0 1 AC 1\nR1 a b {r1}\nR2 b 0 1k\n.end\n"
        ))
        .unwrap();
        let output = engine
            .build_circuit(&deck)
            .unwrap()
            .get_node_by_name("b")
            .unwrap();
        let sens = engine
            .run_sensitivity_linearized(&deck, output, None)
            .unwrap();
        close(sens.output_value, 0.5);
        close(sens.get("V1").unwrap().absolute, slope);
        close(sens.get("R2").unwrap().absolute, 2.5e-4);
        if r1.starts_with("1k") {
            close(sens.get("R1").unwrap().absolute, -2.5e-4);
        }

        let ac = engine.run_ac(&deck, &[1.]).unwrap();
        close(ac[0].voltages[output - 1].re, ac_gain);
    }
}

#[test]
fn dc_transfer_retains_the_resistor_ac_override() {
    // LTspice 26.1.1 gives the same divider gain for .TF as for .AC.
    let deck =
        Netlist::parse("divider\nV1 a 0 1 AC 1\nR1 a b 1k AC=3k\nR2 b 0 1k\n.tf V(b) V1\n.end\n")
            .unwrap();
    let tf = Engine::default()
        .run_transfer_function_with_abort(&deck, "b", None, false, "V1", &rspice_core::NoAbort)
        .unwrap();
    close(tf.gain, 0.25);
    close(tf.input_impedance, 4000.);
    close(tf.output_impedance, 750.);
}

#[test]
fn behavioral_resistor_noise_matches_the_scalar_policy_at_zero_bias() {
    use rspice_core::{NoAbort, constants::K_BOLTZMANN};
    for (options, r, temperature) in [
        ("NOISY=1", 1000., 300.15),
        ("", 1000., 300.15),
        ("NOISY=0", 0., 300.15),
        ("DTEMP=10 SCALE=2 M=4", 500., 310.15),
        ("AC=100", 100., 300.15),
    ] {
        let deck = Netlist::parse(&format!(
            "noise resistor\nI1 0 out 0 AC 1\nVbias control 0 1\n\
             R1 out 0 {{1000*V(control)}} {options}\n.end\n"
        ))
        .unwrap();
        let noise = Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "I1",
                &[1., 2.],
                300.15,
                &NoAbort,
            )
            .unwrap();
        for point in noise {
            close(
                point.output_noise_density,
                4. * K_BOLTZMANN * temperature * r,
            );
            assert_eq!(point.contributions.len(), usize::from(r > 0.));
        }
    }
}

#[test]
fn behavioral_resistance_uses_the_held_time_for_ac_and_noise() {
    use rspice_core::{NoAbort, constants::K_BOLTZMANN, engine::SmallSignalCardResult};
    let deck = Netlist::parse(
        "resistor at a held instant\nI1 0 out 1m AC 1\n\
         R1 out 0 {1000*(1+time/1u)}\n\
         .tran 100n 2u\n.ac lin 1 1 1\n.noise V(out) I1 lin 2 1 2\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let ac = engine
        .run_small_signal_at_transient_times(&deck, 1, &[1e-6], &NoAbort)
        .unwrap();
    let SmallSignalCardResult::Ac(points) = &ac[0].result else {
        panic!()
    };
    close(points[0].voltages[0].re, 2000.);
    let noise = engine
        .run_small_signal_at_transient_times(&deck, 2, &[1e-6], &NoAbort)
        .unwrap();
    let SmallSignalCardResult::Noise(points) = &noise[0].result else {
        panic!()
    };
    close(
        points[0].output_noise_density,
        4. * K_BOLTZMANN * 300.15 * 2000.,
    );
}

fn seeded_values(count: usize) -> Vec<f64> {
    let mut context = rspice_core::netlist::ParamContext::new();
    context.set_random_seed(37);
    (0..count)
        .map(|_| rspice_core::netlist::expr::eval_expression("aunif(100,1)", &context).unwrap())
        .collect()
}

/// The resistors of one model share what its card draws, also where the value
/// waits for the temperature, as in LTspice 26.1.1.
#[test]
fn the_resistors_of_a_model_share_its_sample_in_both_stamp_forms() {
    let expected = seeded_values(1)[0];
    for tolerance in [0, 1000] {
        let source = format!(
            "* instance sampling\n.OPTIONS SEED=37\n.OPTIONS DEVICE ZERORESISTANCETOL={tolerance}\n\
             .MODEL rm R(RSH={{TEMP*0+aunif(100,1)}})\n\
             V1 a 0 1\nV2 b 0 1\nR1 a 0 rm L=1 W=1\nR2 b 0 rm L=1 W=1\n.END\n"
        );
        let result = Engine::default()
            .run_dc_op(&Netlist::parse(&source).unwrap())
            .unwrap();
        for name in ["V1", "V2"] {
            let actual = -1.0 / result.branch_current_named(name).unwrap();
            assert!(
                (actual - expected).abs() < 1e-8,
                "branch tolerance {tolerance}, {name}: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn flicker_and_electrical_parameters_share_the_same_model_sample() {
    let source = "* correlated model fields\n.OPTIONS SEED=37\n\
                  .MODEL rm R(RSH={TEMP*0+aunif(100,1)} KF={RSH} AF=1)\n\
                  R1 a 0 rm L=1 W=1\n.END\n";
    let circuit = Engine::default()
        .build_circuit(&Netlist::parse(source).unwrap())
        .unwrap();
    let flicker = circuit.resistor_storage().flicker[0].unwrap();
    let coefficient = flicker.coefficient * 2.0_f64.powi(flicker.binary_scale);
    assert_eq!(
        coefficient,
        circuit.resistor_storage().reported_resistances[0]
    );
}

#[test]
fn behavioral_resistor_policy_does_not_discard_a_model_sample() {
    let source = "* behavioral model sampling\n.OPTIONS SEED=37\nV1 out 0 1\n\
                  .MODEL rm R(R={TEMP*0+aunif(100,1)})\n\
                  R1 out 0 R={1+0*V(out)} rm\n.END\n";
    let result = Engine::default()
        .run_dc_op(&Netlist::parse(source).unwrap())
        .unwrap();
    let actual = -1.0 / result.branch_current_named("V1").unwrap();
    let expected = seeded_values(1)[0];
    assert!((actual - expected).abs() < 1e-8, "{actual} != {expected}");
}

#[test]
fn resistor_copies_include_series_and_parallel_parasitics() {
    for mult in [1, 3] {
        for tol in [0, 2000] {
            for (parasitic, conductance, cap) in [
                ("Rser=1k", 1. / 2100., 0.),
                ("Rpar=1k", 1. / 1100. + 1e-3, 0.),
                ("Cpar=1u", 1. / 1100., 1e-6),
            ] {
                let deck = Netlist::parse(&format!(
                    "nested copies\n.options DEVICE ZERORESISTANCETOL={tol}\n\
                     V1 a 0 1 AC 1\nX1 a outer copies={mult}\n\
                     .subckt outer a params: copies=1\nX2 a inner count={{copies}}\n.ends\n\
                     .subckt inner p params: count=1\n\
                     R1 p 0 1k TC1=0.01 DTEMP=10 {parasitic} M={{count}}\n.ends\n.end\n"
                ))
                .unwrap();
                let engine = Engine::default();
                let current = -(mult as f64) * conductance;
                close(
                    engine
                        .run_dc_op(&deck)
                        .unwrap()
                        .branch_current_named("V1")
                        .unwrap(),
                    current,
                );
                let ac = engine.run_ac(&deck, &[1000.]).unwrap();
                let index = ac[0].branch_names.iter().position(|n| n == "V1").unwrap();
                let i = ac[0].currents[index];
                close(i.re, current);
                close(i.im, -(mult as f64) * std::f64::consts::TAU * 1000. * cap);
            }
        }
    }
}

#[test]
fn zero_ac_resistance_is_omitted_only_in_ltspice_and_qspice_profiles() {
    let engine = Engine::default();
    // LTspice 26.1.1 and QSPICE64 (2026-10-27) give 1/2 with AC=0
    // and 1/4 with AC=3k. Native RSpice allows a true AC short.
    for (options, zero_gain) in [
        (".options rspice_dialect=ltspice", 0.5),
        (".options rspice_dialect=qspice", 0.5),
        (".options rspice_source=ltspice", 1.0),
        ("", 1.0),
    ] {
        for (device, gain) in [
            ("R1 a b 1k AC=0", zero_gain),
            ("R1 a b 1k AC=3k", 0.25),
            (
                ".subckt arm p n\nR1 p n 2k M=2 AC={z}\n.ends\nX1 a b arm",
                zero_gain,
            ),
        ] {
            let deck = Netlist::parse(&format!(
                "AC resistance\n{options}\n.param z=0\nV1 a 0 1 AC 1\n{device}\nR2 b 0 1k\n.end\n"
            ))
            .unwrap();
            let ac = engine.run_ac(&deck, &[1e3]).unwrap();
            let b = ac[0].node_names.iter().position(|n| n == "B").unwrap();
            close(ac[0].voltages[b].re, gain);
            let tf = engine
                .run_transfer_function_with_abort(
                    &deck,
                    "b",
                    None,
                    false,
                    "V1",
                    &rspice_core::NoAbort,
                )
                .unwrap();
            close(tf.gain, gain);
        }
    }
}

#[test]
fn scalar_ac_short_preserves_bias_and_noise_with_or_without_a_reader() {
    use rspice_core::{NoAbort, constants::K_BOLTZMANN};
    for reader in ["", "B1 probe 0 V={1000*I(R1)}"] {
        for ac in [0., 1e-3] {
            let deck = Netlist::parse(&format!(
                "AC short\nV1 a 0 1 AC 1\nR1 a b 1k AC={ac}\nR2 b 0 1k NOISY=0\n{reader}\n.end\n"
            ))
            .unwrap();
            let engine = Engine::default();
            close(
                engine
                    .run_dc_op(&deck)
                    .unwrap()
                    .try_voltage_named("b")
                    .unwrap(),
                0.5,
            );
            let gain = 1000. / (1000. + ac);
            for point in engine.run_ac(&deck, &[1., 1000.]).unwrap() {
                let i = point.node_names.iter().position(|n| n == "B").unwrap();
                close(point.voltages[i].re, gain);
                close(point.voltages[i].im, 0.);
            }
            for point in engine
                .run_noise_named_with_input_source_and_abort(
                    &deck,
                    "b",
                    None,
                    "V1",
                    &[1., 1000.],
                    300.15,
                    &NoAbort,
                )
                .unwrap()
            {
                close(
                    point.output_noise_density,
                    4. * K_BOLTZMANN * 300.15 * ac * gain * gain,
                );
            }
        }
    }
}

#[test]
fn shunted_resistor_lead_is_the_sum_of_its_physical_currents() {
    let engine = Engine::default();
    for reader in ["", "B1 monitor 0 V={1000*I(R1)}"] {
        let deck = Netlist::parse(&format!(
            "shunted resistor\nV1 a 0 1 AC 1\nR1 a 0 1k Rpar=1k Cpar=1u\n{reader}\n.end\n"
        ))
        .unwrap();
        let op = engine.run_dc_op(&deck).unwrap();
        close(op.branch_current_named("V1").unwrap(), -2e-3);
        close(op.branch_current_named("R1").unwrap(), 2e-3);
        close(op.branch_current_named("R1.__INTERNAL").unwrap(), 1e-3);
        close(op.try_dc_observable_named("I(R1)").unwrap(), 2e-3);
        close(op.try_dc_observable_named("P(R1)").unwrap(), 1e-3);
        close(op.try_dc_observable_named("W(R1)").unwrap(), 1e-3);
        close(op.try_dc_observable_named("R1:R").unwrap(), 1000.);
        if !reader.is_empty() {
            close(op.try_voltage_named("monitor").unwrap(), 2.);
        }
        for (v, point) in engine.run_dc_sweep(&deck, "V1", -1., 1., 1.).unwrap() {
            assert!((point.branch_current_named("R1").unwrap() - v * 2e-3).abs() < 1e-12);
            assert!((point.try_dc_observable_named("I(R1)").unwrap() - v * 2e-3).abs() < 1e-12);
            assert!((point.try_dc_observable_named("P(R1)").unwrap() - v * v * 1e-3).abs() < 1e-12);
        }
        for point in engine.run_ac(&deck, &[1000.]).unwrap() {
            let branch =
                |name| point.currents[point.branch_names.iter().position(|n| n == name).unwrap()];
            let i = branch("R1");
            close(i.re, 2e-3);
            close(i.im, std::f64::consts::TAU * 1e-3);
            assert!((i + branch("V1")).norm() < 1e-12);
            close(branch("R1.__INTERNAL").re, 1e-3);
            if !reader.is_empty() {
                let monitor = point
                    .node_names
                    .iter()
                    .position(|n| n == "MONITOR")
                    .unwrap();
                assert!((point.voltages[monitor] - i * 1000.).norm() < 1e-9);
            }
        }
    }
}

#[test]
fn resistor_lead_works_in_feedback_and_with_series_and_dynamic_shunts() {
    let engine = Engine::default();
    let deck =
        Netlist::parse("feedback\nV1 a 0 1\nR1 a b 1k Rpar=1k\nB1 b 0 V={500*I(R1)}\n.end\n")
            .unwrap();
    close(
        engine
            .run_dc_op(&deck)
            .unwrap()
            .try_voltage_named("b")
            .unwrap(),
        0.5,
    );
    let deck = Netlist::parse(
        "series and shunts\nV1 a 0 PWL(0 0 1m 1)\n\
         R1 a 0 1k Rser=100 Rpar=1k Cpar=1u\n\
         B1 monitor 0 V={1000*I(R1)}\n.end\n",
    )
    .unwrap();
    let tr = engine.run_tran(&deck, 1e-3, 1e-5).unwrap();
    let source = tr.try_branch_current_waveform_named("V1").unwrap();
    let resistor = tr.try_branch_current_waveform_named("R1").unwrap();
    let monitor = tr.try_voltage_waveform_named("monitor").unwrap();
    for ((&s, &i), &v) in source.iter().zip(resistor).zip(monitor) {
        assert!((s + i).abs() < 1e-12 && (v - 1000. * i).abs() < 1e-9);
    }
    assert!(resistor.last().unwrap() > &1.5e-3);
}

#[test]
fn resistor_sweep_and_sampled_multipliers_bind_all_helpers_once() {
    let engine = Engine::default();
    let deck = Netlist::parse(
        "resistor copy sweep\n.param copies=1\nV1 a 0 1\n\
         R1 a 0 1k MULT={copies} Rser=500 Rpar=1k\n.end\n",
    )
    .unwrap();
    let runs = engine.run_step(&deck, "copies", &[1., 3., 1.]).unwrap();
    assert_eq!(runs.len(), 3);
    for (copies, op) in runs {
        close(op.branch_current_named("V1").unwrap(), -copies * 1e-3);
        close(op.branch_current_named("R1").unwrap(), copies * 1e-3);
        close(
            op.branch_current_named("R1.__INTERNAL").unwrap(),
            copies * 5e-4,
        );
    }

    // Check both the sampled device and its successor. Re-evaluating the
    // owner's M for a helper would shift the draw used by R2.
    let sample = |extra: &str| {
        let deck = Netlist::parse(&format!(
            "sampled copies\n.options SEED=37\nV1 a 0 1\nV2 b 0 1\n\
             R1 a 0 1k M={{aunif(3,0.2)}} {extra}\n\
             R2 b 0 1k M={{aunif(3,0.2)}}\n.end\n"
        ))
        .unwrap();
        engine.run_dc_op(&deck).unwrap()
    };
    let single = sample("");
    let pair = sample("Rpar=1k");
    let first = single.branch_current_named("V1").unwrap();
    let second = single.branch_current_named("V2").unwrap();
    assert_ne!(first, second);
    close(pair.branch_current_named("V1").unwrap(), 2. * first);
    close(pair.branch_current_named("V2").unwrap(), second);
}

#[test]
fn reversed_resistor_preserves_dialect_specific_terminal_and_intrinsic_values() {
    use rspice_core::engine::{SimulationConfig, SpiceDialect};
    let deck = Netlist::parse("reversed resistor\nV1 a 0 1\nR1 0 a 1k Rpar=1k\n.end\n").unwrap();
    for spice_dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig {
            spice_dialect,
            ..SimulationConfig::default()
        });
        let op = engine.run_dc_op(&deck).unwrap();
        let native = spice_dialect == SpiceDialect::BestAvailable;
        close(op.branch_current_named("V1").unwrap(), -2e-3);
        close(
            op.try_dc_observable_named("I(R1)").unwrap(),
            if native { -2e-3 } else { -1e-3 },
        );
        close(op.try_dc_observable_named("P(R1)").unwrap(), 1e-3);
        assert_eq!(op.branch_current_named("R1.__INTERNAL").is_some(), native);
    }
}

#[test]
fn an_ac_short_on_a_thermal_resistor_or_dc_open_only_blocks_small_signal_runs() {
    let engine = Engine::default();
    for (device, gain) in [("RMOD L=1 A=1", 0.5), ("1e308 SCALE=2", 0.)] {
        let deck = Netlist::parse(&format!(
            "AC short outside the scalar branch model\n\
             V1 a 0 1 AC 1\nR1 a b {device} AC=0\nR2 b 0 1k\n\
             .model RMOD R (LEVEL=2 RESISTIVITY=1000 HEATCAPACITY=1)\n.end\n"
        ))
        .unwrap();
        let circuit = engine.build_circuit(&deck).unwrap();
        assert!(
            circuit
                .resistor_storage()
                .small_signal_conductances
                .iter()
                .all(|g| g.is_finite())
        );
        let op = engine.run_dc_op(&deck).unwrap();
        assert!((op.try_voltage_named("b").unwrap() - gain).abs() < 1e-9);
        for (v, point) in engine.run_dc_sweep(&deck, "V1", 0., 1., 1.).unwrap() {
            assert!((point.try_voltage_named("b").unwrap() - gain * v).abs() < 1e-9);
        }
        let ac = engine.run_ac(&deck, &[1.]).unwrap_err();
        let noise = engine
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "b",
                None,
                "V1",
                &[1.],
                300.15,
                &rspice_core::NoAbort,
            )
            .unwrap_err();
        for error in [ac, noise] {
            let message = error.to_string();
            assert!(
                message.contains("R1") && message.contains("AC short"),
                "{message}"
            );
        }
    }
}

#[test]
fn behavioral_resistor_lead_agrees_with_controlled_sources_and_keeps_its_own_power() {
    let deck = Netlist::parse(
        "behavioral resistor lead\nV1 a 0 1\n\
         R1 a 0 {900+100*V(a)} Rpar=1k\n\
         B1 monitor 0 V={1000*I(R1)}\nF1 0 obs R1 1\nR2 obs 0 1k\n.end\n",
    )
    .unwrap();
    let op = Engine::default().run_dc_op(&deck).unwrap();
    close(op.branch_current_named("R1").unwrap(), 2e-3);
    close(op.try_dc_observable_named("I(R1)").unwrap(), 2e-3);
    close(op.try_dc_observable_named("P(R1)").unwrap(), 1e-3);
    close(op.try_voltage_named("monitor").unwrap(), 2.);
    close(op.try_voltage_named("obs").unwrap(), 2.);
}
