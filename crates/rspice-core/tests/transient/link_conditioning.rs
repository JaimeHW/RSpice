use rspice_core::{Engine, Netlist};

#[test]
fn static_self_sensing_currents_keep_their_signal_and_noiseless_branch() {
    let engine = Engine::default();
    for law in [
        "8Meg*V(x,y)",
        "V(x,y)/125n",
        "8Meg*V(x)-8Meg*V(y)",
        "-8Meg*V(y,x)",
    ] {
        let deck = Netlist::parse(&format!(
            "behavioral divider\n.param supply=12\nV1 in 0 {{supply}} AC {{supply}}\n\
             R1 in a 1G\nVX a x 0\nB1 x y I={{ {law} }}\nVY y b 0\nR2 b 0 1G\n\
             B2 read 0 V={{1G*I(B1)}}\n.end"
        ))
        .unwrap();
        let op = engine.run_dc_op(&deck).unwrap();
        let ac = engine.run_ac(&deck, &[1e3]).unwrap().pop().unwrap();
        let tran = engine.run_tran(&deck, 1e-9, 1e-11).unwrap();
        let circuit = engine.build_circuit(&deck).unwrap();
        for signal in ["b", "read"] {
            let index = circuit.get_node_by_name(signal).unwrap() - 1;
            assert!(
                (op.try_voltage_named(signal).unwrap() - 6.).abs() < 1e-7,
                "{law}"
            );
            assert!(
                (ac.voltages[index].re - 6.).abs() < 1e-7,
                "{law}: {:?}",
                ac.voltages[index]
            );
            assert!(
                tran.try_voltage_waveform_named(signal)
                    .unwrap()
                    .iter()
                    .all(|v| (v - 6.).abs() < 1e-5),
                "{law}"
            );
        }
        let b = circuit.get_node_by_name("b").unwrap();
        let density = engine.run_noise(&deck, b, &[1e3], 300.).unwrap()[0].output_noise_density;
        let expected = 4. * rspice_core::constants::K_BOLTZMANN * 300. * 5e8;
        assert!((density / expected - 1.).abs() < 1e-9, "{law}: {density:e}");
        let slope = engine
            .run_sensitivity(&deck, b, "supply", 12., None)
            .unwrap();
        assert!((slope - 0.5).abs() < 1e-6, "{law}: {slope:e}");
    }
}

#[test]
fn static_current_conditioning_preserves_scaling_and_excludes_other_laws() {
    let engine = Engine::default();
    let deck = Netlist::parse(
        "M and temperature\n.options temp=37 tnom=27\n\
        V1 in 0 1u AC 1u\nB1 in x I={2Meg*V(in,x)} M=2 TC1=.1\nR1 x 0 125n\nRweak x 0 1G\n.end",
    )
    .unwrap();
    let op = engine.run_dc_op(&deck).unwrap();
    assert!((op.branch_current_named("B1").unwrap() - 4.).abs() < 1e-9);
    for law in [
        "{8Meg*V(a,b)} nojacob",
        "{8Meg*V(a,b)+1p}",
        "{8Meg*V(a,b)+time}",
        "{8Meg*V(a,b)*smallsig()}",
        "{8Meg*V(a,b)^2}",
        "{8Meg*V(in,b)}",
        "{V(a,b)}",
    ] {
        let deck = Netlist::parse(&format!(
            "other laws\nV1 in 0 12 AC 12\nR1 in a 1G\nB1 a b I={law}\nR2 b 0 1G\n.end"
        ))
        .unwrap();
        let circuit = engine.build_circuit(&deck).unwrap();
        assert!(circuit.get_branch_by_name("B1").is_none(), "{law}");
    }
}

#[test]
fn weak_plates_still_drive_a_large_capacitor_during_transient_steps() {
    let engine = Engine::default();
    for value in ["1", "PWL(0 0 1n 1)"] {
        let net = Netlist::parse(&format!(
            "capacitive divider\nV1 in 0 {value}\nC1 in x 1f\nC2 x y 10\nC3 y 0 1f\n.end"
        ))
        .unwrap();
        let result = engine.run_tran(&net, 1e-9, 1e-11).unwrap();
        let input = result.try_voltage_waveform_named("in").unwrap();
        let out = result.try_voltage_waveform_named("y").unwrap();
        for (&v, &y) in input.iter().zip(out) {
            assert!(
                (y - 0.5 * v).abs() < 1e-9,
                "{value}: {v} V input, {y} V output"
            );
        }
    }
}

#[test]
fn shunted_current_ramps_keep_ordinary_ladders_nodal() {
    let engine = Engine::default();
    for (ramp, plate, protect) in [
        ("0 0 1u 1m", "1p", false),
        ("0 0 1u -1m", "1p", false),
        ("0 0 1u 1m", "1e-23", true),
        ("0 0 1u 1m 2u 0", "1p", true),
    ] {
        let deck = Netlist::parse(&format!(
            "Norton\nI1 0 rail PWL({ramp})\nR0 rail 0 1k\nR1 rail x 1k\nR2 x y 1k\n\
             C1 x 0 1p\nC2 y 0 {plate}\n.end"
        ))
        .unwrap();
        let circuit = engine.build_circuit(&deck).unwrap();
        for link in ["R1", "R2"] {
            assert_eq!(
                circuit.get_branch_by_name(link).is_some(),
                protect,
                "{ramp} {plate}"
            );
        }
    }
    let deck = Netlist::parse(
        "strong Norton\nI1 0 rail PWL(0 0 1u 100Meg)\nR0 rail 0 1\nR1 rail z 1\nC1 z 0 1e-23\n.end",
    )
    .unwrap();
    let trace = engine.run_tran(&deck, 0.5e-6, 20e-9).unwrap();
    let end = trace
        .try_branch_current_waveform_named("R1")
        .unwrap()
        .last()
        .unwrap();
    assert!((end - 1e-9).abs() < 1e-13, "{end}");
}

#[test]
fn a_ramp_can_supply_a_weak_capacitor_through_one_link() {
    // There is no DC voltage to reveal the cancellation. The ramp
    // delivers 1 nA, including when the capacitor names an initial charge.
    for link in ["R1 rail z 1", "G1 rail z rail z 1", "B1 rail z I=V(rail,z)"] {
        for initial in ["", " IC=0"] {
            let deck = Netlist::parse(&format!(
                "direct ramp\nV1 rail 0 PWL(0 0 1u 100Meg)\n{link}\nC1 z 0 1e-23{initial}\n.end"
            ))
            .unwrap();
            let trace = Engine::default().run_tran(&deck, 0.5e-6, 20e-9).unwrap();
            let end = |name| {
                *trace
                    .try_branch_current_waveform_named(name)
                    .unwrap()
                    .last()
                    .unwrap()
            };
            assert!((end("V1") + 1e-9).abs() < 1e-13);
            assert!((end(&link[..2]) - 1e-9).abs() < 1e-13, "{link}{initial}");
        }
    }
}

#[test]
fn stored_energy_can_supply_a_weak_capacitor_through_one_link() {
    use rspice_core::{NoAbort, engine::TransientStartupMode};

    // Both discharges start at 100 V and decay in 100 us. The 1 fF
    // plate draws about 0.6 nA after half a time constant, through a
    // 100 microohm trace with only a few ulps across it.
    for storage in [
        "Cx 0 x 1u IC=-100\nCz z 0 1f IC=100",
        "Cx x 0 1u\nCz z 0 1f\n.ic V(x)=100 V(z)=100",
        ".subckt hold p\nCx p 0 1u\n.ic V(p)=100\n.ends\nXh x hold\nCz z 0 1f",
        "Lx x 0 10m IC=-1\nCz z 0 1f\n.options method=gear",
    ] {
        let deck = Netlist::parse(&format!(
            "stored charge\n{storage}\nR0 x 0 100\nR1 x z 100u\n.end"
        ))
        .unwrap();
        let trace = Engine::default()
            .run_tran_with_startup_mode_and_abort(
                &deck,
                50e-6,
                1e-6,
                TransientStartupMode::Uic,
                &NoAbort,
            )
            .unwrap();
        let end = |name| {
            *trace
                .try_branch_current_waveform_named(name)
                .unwrap()
                .last()
                .unwrap()
        };
        let (feed, plate) = (end("R1"), end("Cz"));
        assert!(
            (plate + 1e-9 * (-0.5_f64).exp()).abs() < 2e-13,
            "{storage}: {plate:e}"
        );
        assert!(
            (feed - plate).abs() < 1e-14,
            "{storage}: {feed:e}, {plate:e}"
        );
    }
}

#[test]
fn passive_voltage_bounds_stop_at_their_own_supply() {
    for supply in [
        "V1 low 0 0",
        "V1 low 0 1",
        "V1 low reference 1\nRref reference 0 1k",
        "V1 low reference .5\nV2 reference 0 .5",
        "V1 a b 1\nRb b 0 1k\nE1 low 0 a b .5",
        "V1 a 0 1\nV2 b 0 .5\nRref reference 0 1k\nE1 low reference a b 2",
        "V1 low 0 1\n.ic V(x)=0 V(y)=.5\nC3 aux 0 1u IC=100Meg\nR3 aux 0 1",
        "V1 in 0 PWL(0 0 1u 1)\nE1 low 0 in 0 .5",
        "V1 in 0 0\nE1 low 0 in 0 100Meg",
    ] {
        let deck = Netlist::parse(&format!(
            "partitioned loads\n{supply}\nR1 low x 1k\nR2 x y 1k\nC1 x 0 1p\nC2 y 0 1p\n\
             VH high 0 PWL(0 0 1u 100Meg)\nRH high z 1\nCH z 0 1e-23\n.end"
        ))
        .unwrap();
        let circuit = Engine::default().build_circuit(&deck).unwrap();
        assert!(circuit.get_branch_by_name("RH").is_some());
        for link in ["R1", "R2"] {
            assert!(
                circuit.get_branch_by_name(link).is_none(),
                "{supply} {link}"
            );
        }
    }
}

#[test]
fn a_ramp_preserves_each_link_current_as_a_winding_starts_conducting() {
    use rspice_core::engine::TransientStartupMode;
    use rspice_core::numerics::integration::IntegrationMethod;
    use rspice_core::{NoAbort, SimulationConfig};
    use std::sync::Arc;

    let step = 1e-9;
    let engine = Engine::new(SimulationConfig {
        integration_method: IntegrationMethod::BackwardEuler,
        locked_time_grid: Some(Arc::new((0..=12).map(|n| f64::from(n) * step).collect())),
        max_timestep: step,
        ..SimulationConfig::default()
    });
    // The 1 H winding gains k/12 nA on step k. At 1 V the 10 nΩ
    // drop is below one ulp, even with all the current in one link.
    for (links, initial, probes) in [
        ("R1 rail z 10n", Some(0.), &[("R1", 1.)][..]),
        ("R1 rail z 10n", Some(1e-9), &[("R1", 1.)][..]),
        (
            "R1 rail a 10n\nVm a z 0",
            Some(1e-9),
            &[("R1", 1.), ("Vm", 1.)][..],
        ),
        (
            "Vn c b 0\nVm b a 0\nR1 rail a 10n\nR2 c z 10n",
            Some(1e-9),
            &[("R1", 1.), ("Vm", -1.), ("Vn", -1.), ("R2", 1.)][..],
        ),
        ("R1 z rail 1u", None, &[("R1", -1.)][..]),
        (
            "R1 rail z 10n\nR2 rail z 10n",
            None,
            &[("R1", 0.5), ("R2", 0.5)][..],
        ),
        ("G1 rail z rail z 100Meg", None, &[("G1", 1.)][..]),
    ] {
        let expected = initial.unwrap_or(0.) + 6.5e-9;
        let initial = initial.map_or_else(String::new, |i| format!(" IC={i:e}"));
        let deck = Netlist::parse(&format!(
            "winding ramp\nV1 rail 0 PWL(0 0 12n 1)\n{links}\nL1 z 0 1{initial}\n.ic V(z)=0\n.end"
        ))
        .unwrap();
        let trace = engine
            .run_tran_with_startup_mode_and_abort(
                &deck,
                12. * step,
                step,
                TransientStartupMode::Uic,
                &NoAbort,
            )
            .unwrap();
        for &(name, fraction) in probes.iter().chain(&[("L1", 1.), ("V1", -1.)]) {
            let current = trace.try_branch_current_waveform_named(name).unwrap();
            let end = current.last().unwrap();
            assert!(
                (end - fraction * expected).abs() < 1e-14,
                "{links}{initial} {name} {end:e}"
            );
        }
    }
}

#[test]
fn a_small_ramp_preserves_displacement_current_above_abstol() {
    // 1 V/ms into 1.2 fF draws 1.2 pA. At 0.9 V the 250 micro-ohm
    // drop is 3e-16 V. Subtracting rounded nodal voltages loses 11%.
    for link in [
        "R1 rail z 250u",
        "G1 rail z rail z 4k",
        "B1 rail z I=4000*V(rail,z)",
    ] {
        let deck = Netlist::parse(&format!(
            "small ramp\nV1 rail 0 PWL(0 0 1m 1)\n{link}\nC1 z 0 1.2f\n\
             Ra off1 off2 250u\nRb off2 0 1k\nCa off1 0 1e-29\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        assert!(
            engine
                .build_circuit(&deck)
                .unwrap()
                .get_branch_by_name("Ra")
                .is_none()
        );
        let trace = engine.run_tran(&deck, 0.9e-3, 1e-5).unwrap();
        for name in [&link[..2], "C1"] {
            let i = trace.try_branch_current_waveform_named(name).unwrap();
            assert!((i.last().unwrap() - 1.2e-12).abs() < 1e-18, "{link} {name}");
        }
    }
}

#[test]
fn a_series_stack_can_cross_the_current_budget_together() {
    // Each ramp alone moves a one-ohm conductor by less than ABSTOL
    // per ulp. The series combination needs the extra current equation.
    for bias in [
        "V2 ref 0 PWL(0 0 1u 3k)",
        "V2 a b PWL(0 0 1u 3k)\nRa ref a 1\nRb b 0 1",
    ] {
        let deck = Netlist::parse(&format!(
            "series ramps\nV1 rail ref PWL(0 0 1u 3k)\n{bias}\nR1 rail z 1\nC1 z 0 1e-19\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        assert!(
            engine
                .build_circuit(&deck)
                .unwrap()
                .get_branch_by_name("R1")
                .is_some()
        );
        let trace = engine.run_tran(&deck, 0.5e-6, 10e-9).unwrap();
        let link = trace.try_branch_current_waveform_named("R1").unwrap();
        assert!((link.last().unwrap() - 600e-12).abs() < 1e-14, "{bias}");
    }
}

#[test]
fn a_balanced_wheatstone_bridge_can_span_multiple_links() {
    // Both taps sit at 4/9 of the rail. Their Thevenin resistances are
    // 4/9 and 8/9 ohm, so the bridge sees 4/3 ohm in parallel with it.
    for (parallel, fraction, branches) in [("", 2. / 5., 4), ("R7 x y 2", 2. / 7., 5)] {
        let deck = Netlist::parse(&format!(
            "bridge\nV1 in 0 1\nE1 rail 0 in 0 100Meg\n\
             R1 rail x 1\nR2 x 0 1\nR3 rail y 2\nR4 y 0 2\n\
             RA x a 2\nRB a 0 2\nRC y b 4\nRD b 0 4\n\
             R5 x mid 1\nR6 mid y 1\n{parallel}\nI1 y x 1n\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        // Only the bridge paths need current rows, not the divider arms.
        assert_eq!(
            engine.build_circuit(&deck).unwrap().num_branches(),
            branches
        );
        let op = engine.run_dc_op(&deck).unwrap();
        let trace = engine.run_tran(&deck, 1e-7, 1e-8).unwrap();
        for name in ["R5", "R6"] {
            let dc = op.try_dc_observable_named(&format!("I({name})")).unwrap();
            let currents = trace.try_branch_current_waveform_named(name).unwrap();
            for &value in std::iter::once(&dc).chain(currents) {
                assert!(
                    (value - fraction * 1e-9).abs() < 1e-13,
                    "{parallel} {name} {value}"
                );
            }
        }
    }
}

#[test]
fn local_current_laws_supply_a_real_dc_return_even_when_metered() {
    for link in [
        "G1 rail z rail z 1",
        "G1 rail z z rail -1\nBobs seen 0 V={1e9*I(G1)}",
        "B1 rail z I=V(rail,z)",
        "G1 rail x rail x 1\nB1 x z I=V(x,z)",
    ] {
        let deck = Netlist::parse(&format!(
            "conductive return\nV1 in 0 PWL(0 1 1u 2)\nE1 rail 0 in 0 100Meg\n\
             {link}\nI1 z 0 1n\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let circuit = engine.build_circuit(&deck).unwrap();
        assert!(circuit.no_dc_path_nodes().is_empty(), "{link}");
        let op = engine.run_dc_op(&deck).unwrap();
        assert!((op.branch_current_named("E1").unwrap() + 1e-9).abs() < 1e-13);
        let trace = engine.run_tran(&deck, 1e-6, 50e-9).unwrap();
        // A false 1 fS reference at the load would draw another 200 nA.
        for &value in trace.try_branch_current_waveform_named("E1").unwrap() {
            assert!((value + 1e-9).abs() < 1e-13, "{link} {value}");
        }
        if link.contains("Bobs") {
            for &sense in trace.try_voltage_waveform_named("seen").unwrap() {
                assert!((sense - 1.).abs() < 1e-6, "{sense}");
            }
        }
    }
}

#[test]
fn self_conductance_joins_floating_nodes_without_grounding_them() {
    let engine = Engine::default();
    // A pair that nothing connects to ground is measured from a node of its
    // own, so nothing is missing there.
    for (current, unset) in [("I1 x y 1n", 0), ("I1 x 0 1n", 2)] {
        let deck = Netlist::parse(&format!(
            "floating pair\nV1 ref 0 1\nG1 x y x y 1\n{current}\n.end"
        ))
        .unwrap();
        let circuit = engine.build_circuit(&deck).unwrap();
        assert_eq!(circuit.no_dc_path_nodes().len(), unset);
        if current.contains("x y") {
            let op = engine.run_dc_op(&deck).unwrap();
            let drop = op.try_voltage_named("x").unwrap() - op.try_voltage_named("y").unwrap();
            assert!((drop + 1e-9).abs() < 1e-13);
        } else {
            assert!(engine.run_dc_op(&deck).is_err());
        }
    }
    for open in [
        "G1 rail z rail z 0",
        "B1 rail z I={0*V(rail,z)}",
        "C1 rail z 1p",
    ] {
        let deck = Netlist::parse(&format!(
            "no DC return\nV1 rail 0 1 AC 1\n{open}\nI1 z 0 1n\n.end"
        ))
        .unwrap();
        assert!(engine.run_dc_op(&deck).is_err(), "{open}");
    }
}

#[test]
fn a_generated_common_mode_preserves_passive_and_open_loads() {
    // The 100 MV/us ramp delivers 1 nA into the capacitor, even though
    // the one-ohm drop is below the spacing of voltages at either end.
    for link in [
        "R1 rail z 1",
        "G1 rail z rail z 1",
        "B1 rail z I={V(rail,z)}",
        "S1 rail z in 0 sw\n.model sw SW(ron=1 roff=1 vt=.5 vh=.1)",
    ] {
        let deck = Netlist::parse(&format!(
            "small plate\nV1 in 0 PWL(0 1 1u 2)\nE1 rail 0 in 0 100Meg\n\
             {link}\nC1 z 0 1e-23\n.end"
        ))
        .unwrap();
        let trace = Engine::default().run_tran(&deck, 1e-6, 50e-9).unwrap();
        let value = *trace
            .try_branch_current_waveform_named(&link[..2])
            .unwrap()
            .last()
            .unwrap();
        assert!((value - 1e-9).abs() < 1e-13, "{link} {value}");
    }
    let deck = Netlist::parse(
        "open chain\nV1 in 0 1\nE1 rail 0 in 0 100Meg\n\
         R1 rail x 1.29\nR2 x y 1.101\nR3 y z 1.102\n.end",
    )
    .unwrap();
    let op = Engine::default().run_dc_op(&deck).unwrap();
    for name in ["I(R1)", "I(R2)", "I(R3)"] {
        let current = op.try_dc_observable_named(name).unwrap();
        assert!(current.abs() < 1e-13, "{name} {current}");
    }
}

#[test]
fn opposing_independent_loads_need_the_net_current_at_their_terminal() {
    // Each source alone is large enough for nodal stamping. Their net
    // current is lost even if the source sum is exact.
    let expected = 100.0 - 99.999999999;
    for pair in [
        "I1 z 0 100\nI2 0 z 99.999999999",
        "I2 0 z 99.999999999\nI1 z 0 100",
    ] {
        let deck = Netlist::parse(&format!(
            "opposed\nV1 rail 0 100Meg\nR1 rail z 1\n{pair}\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let dc = engine.run_dc_op(&deck).unwrap();
        let trace = engine.run_tran(&deck, 1e-7, 1e-8).unwrap();
        let initial = dc.try_dc_observable_named("I(R1)").unwrap();
        let currents = trace.try_branch_current_waveform_named("R1").unwrap();
        for &current in std::iter::once(&initial).chain(currents) {
            assert!((current - expected).abs() < 1e-13, "{pair} {current}");
        }
    }
}

#[test]
fn metered_capacitive_divider_preserves_charge_through_a_slope_change() {
    let deck = Netlist::parse(
        "metered ramp\nV1 in 0 PWL(0 0 5n 1 10n -0.2)\nC1 in x 1e-18\n\
         VA x a 0\nC2 a b 10m\nVB b y 0\nC3 y 0 2e-18\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 10e-9, 1e-10).unwrap();
    let input = result.try_voltage_waveform_named("in").unwrap();
    let out = result.try_voltage_waveform_named("y").unwrap();
    let current = |name| result.try_branch_current_waveform_named(name).unwrap();
    let (source, left, right) = (current("V1"), current("VA"), current("VB"));
    for (i, &t) in result.time.iter().enumerate() {
        assert!((out[i] - input[i] / 3.).abs() < 1e-9, "t={t}: {}", out[i]);
        assert!((source[i] + left[i]).abs() < 1e-15, "t={t}");
        assert!((left[i] - right[i]).abs() < 1e-15, "t={t}");
    }
}

/// A line of `sections` that shares only ground with the circuit it is
/// written into.
fn line_beside(sections: usize) -> String {
    (1..=sections)
        .map(|k| format!("RL{k} l{} l{k} 1k\nCL{k} l{k} 0 1p\n", k - 1))
        .collect::<String>()
        + "VL l0 0 1\n"
}

#[test]
fn metered_capacitive_divider_with_the_output_stamp_first() {
    for sections in [0, 150] {
        let net = Netlist::parse(&format!(
            "reverse order\nV1 in 0 PWL(0 0 5n 1 10n -0.2)\nC3 y 0 2f\n\
             VB b y 0\nC2 b a 10\nVA x a 0\nC1 in x 1f\n{}.end",
            line_beside(sections)
        ))
        .unwrap();
        let result = Engine::default().run_tran(&net, 10e-9, 1e-10).unwrap();
        let input = result.try_voltage_waveform_named("in").unwrap();
        let out = result.try_voltage_waveform_named("y").unwrap();
        for (&v, &y) in input.iter().zip(out) {
            assert!(
                (y - v / 3.).abs() < 1e-9,
                "{sections} sections: input={v}, output={y}"
            );
        }
    }
}

#[test]
fn exactly_cancelled_transient_conductances_still_fail() {
    // The bias exists. At every positive time the conductances at p
    // cancel exactly and the source has no path for its one ampere.
    for sections in [0, 150] {
        let net = Netlist::parse(&format!(
            "singular\nV1 in 0 1\nC1 in x 1f\nC2 x y 10\nC3 y 0 1f\n\
             I1 0 p 1\nR1 p 0 1\nR2 p 0 {{if(time>0,-1,1)}}\n{}.end",
            line_beside(sections)
        ))
        .unwrap();
        let error = Engine::default().run_tran(&net, 1e-9, 1e-11).unwrap_err();
        assert!(
            matches!(error, rspice_core::SimulationError::ConvergenceFailed(_)),
            "{sections} sections: {error}"
        );
    }
}

#[test]
fn strong_capacitor_preserves_ac_gain_and_its_small_parameter_derivative() {
    let engine = Engine::default();
    let deck = Netlist::parse(
        "AC divider\n.param cm=10 cl=1f\nV1 in 0 AC 1\n\
         C1 in x {cl}\nC2 x y {cm}\nC3 y 0 1f\n.end",
    )
    .unwrap();
    let y = engine
        .build_circuit(&deck)
        .unwrap()
        .get_node_by_name("y")
        .unwrap();
    let freqs = [1e3, 1., 1e6];
    let gain = 1. / (2. + 1e-15 / 10.);
    for point in engine.run_ac(&deck, &freqs).unwrap() {
        assert_eq!(point.branch_names.len(), 1);
        assert_eq!(point.currents.len(), 1);
        let v = point.voltages[y - 1];
        assert!((v.re - gain).abs() < 1e-12 && v.im.abs() < 1e-12, "{v}");
        let current = -std::f64::consts::TAU * point.frequency * 1e-15 * gain;
        assert!((point.currents[0].im / current - 1.).abs() < 1e-12);
    }
    for (name, value, expected) in [
        ("cm", 10., gain * gain * 1e-15 / 100.),
        ("cl", 1e-15, gain * gain / 1e-15),
    ] {
        for d in engine
            .run_sensitivity_ac(&deck, y, name, value, &freqs, None)
            .unwrap()
        {
            assert!(
                (d / expected - 1.).abs() < 1e-9,
                "{name}: {d:e} vs {expected:e}"
            );
        }
    }
}

#[test]
fn meters_on_a_strong_ac_capacitor_read_the_series_current() {
    let deck = Netlist::parse(
        "series meters\nV1 in 0 AC 1\nC1 in x 1e-18\nVX x a 0\nC2 a b 1\nVY b y 0\nC3 y 0 2e-18\n.end",
    )
    .unwrap();
    let ac = Engine::default()
        .run_ac(&deck, &[1.])
        .unwrap()
        .pop()
        .unwrap();
    let amps = std::f64::consts::TAU * 2e-18 / 3.;
    assert_eq!(ac.branch_names.len(), 3);
    for (name, current) in ac.branch_names.iter().zip(ac.currents) {
        let sign = if name.eq_ignore_ascii_case("V1") {
            -1.
        } else {
            1.
        };
        assert!(
            (current.im / amps - sign).abs() < 1e-12,
            "{name}: {current}"
        );
    }
}

#[test]
fn strong_capacitor_retains_norton_gain_and_thermal_noise() {
    let deck =
        Netlist::parse("Norton\nI1 0 x AC 1\nR1 x 0 1T\nC1 x 0 1f\nC2 x y 10\nC3 y 0 1f\n.end")
            .unwrap();
    let engine = Engine::default();
    let y = engine
        .build_circuit(&deck)
        .unwrap()
        .get_node_by_name("y")
        .unwrap();
    let freqs = [1e3, 30., 5e6];
    let noise = engine.run_noise(&deck, y, &freqs, 300.).unwrap();
    for (ac, point) in engine.run_ac(&deck, &freqs).unwrap().iter().zip(noise) {
        // V(x) = (1 + C3/C2) V(y). Add both shunt currents and the resistor current.
        let ratio = 1. + 1e-15 / 10.;
        let wc = std::f64::consts::TAU * ac.frequency * 1e-15;
        let z = 1. / rspice_core::Complex64::new(1e-12 * ratio, wc * (1. + ratio));
        let gain = ac.voltages[y - 1];
        assert!((gain - z).norm() < 1e-10 * z.norm(), "{gain} vs {z}");
        let density = 4. * rspice_core::constants::K_BOLTZMANN * 300. * 1e-12 * z.norm_sqr();
        assert!((point.output_noise_density / density - 1.).abs() < 1e-10);
    }
}

#[test]
fn high_frequency_lcl_divider_agrees_in_a_sweep_and_at_single_points() {
    let deck =
        Netlist::parse("LCL\nV1 in 0 AC 1\nL1 in x 10m\nC2 x y 10u\nL2 y 0 10m\n.end").unwrap();
    let engine = Engine::default();
    let y = engine
        .build_circuit(&deck)
        .unwrap()
        .get_node_by_name("y")
        .unwrap();
    let freqs = [1e3, 1e11, 20.];
    for ac in engine.run_ac(&deck, &freqs).unwrap() {
        let f = ac.frequency;
        let expected = 1. / (2. - 1. / ((std::f64::consts::TAU * f).powi(2) * 1e-7));
        for point in [&ac, &engine.run_ac(&deck, &[f]).unwrap()[0]] {
            let v = point.voltages[y - 1];
            assert!(
                (v.re - expected).abs() < 1e-12 && v.im.abs() < 1e-12,
                "{f}: {v}"
            );
        }
    }
}

#[test]
fn weak_divider_arms_reach_a_strong_link_across_series_elements() {
    let engine = Engine::default();
    for (left, right, added) in [
        ("VX a x 0", "VY y b 0", 0.),
        ("RX a x 0", "RY y b 0", 0.),
        ("LX a x 1u", "LY y b 1u", 0.),
        ("RX a x 10", "RY y b 10", 20.),
    ] {
        // The intermediate 10-ohm links themselves meet the accuracy
        // budget. Eliminating them can still put 1 nS beside 8 MS.
        let current = 12. / (2e9 + added + 125e-9);
        for link in ["Rlink x y 125n", "Glink x y x y 8Meg", "Slink x y in 0 sw"] {
            let deck = Netlist::parse(&format!(
                "guarded divider\nV1 in 0 12 AC 12\nR1 in a 1G\n{left}\n{link}\n{right}\nR2 b 0 1G\n\
                 .model sw SW(Ron=125n Roff=1T Vt=1)\n.end"
            ))
            .unwrap();
            let op = engine.run_dc_op(&deck).unwrap();
            let name = link.split_whitespace().next().unwrap();
            let check = |amps: f64| {
                assert!((amps - current).abs() < 1e-14, "{left} {link}: {amps:e}");
            };
            check(op.try_voltage_named("b").unwrap() / 1e9);
            check(-op.branch_current_named("V1").unwrap());
            check(op.branch_current_named(name).unwrap());
            let ac = engine.run_ac(&deck, &[1e3]).unwrap().pop().unwrap();
            let branch = ac
                .branch_names
                .iter()
                .position(|s| s.eq_ignore_ascii_case(name))
                .unwrap();
            check(ac.currents[branch].re);
            assert!(ac.currents[branch].im.abs() < 1e-14);
            if left.starts_with('V') {
                let result = engine.run_tran(&deck, 1e-9, 1e-11).unwrap();
                for source in ["VX", "VY"] {
                    for &i in result.try_branch_current_waveform_named(source).unwrap() {
                        check(i);
                    }
                }
            }
        }
    }
}

#[test]
fn reading_both_weak_currents_keeps_the_same_divider() {
    let deck = Netlist::parse(
        "metered arms\nV1 in 0 12 AC 12\nR1 in a 1G\nRlink a b 125n\nR2 b 0 1G\n\
         B1 mismatch 0 V={1G*(I(R1)-I(R2))}\n.end",
    )
    .unwrap();
    let engine = Engine::default();
    let op = engine.run_dc_op(&deck).unwrap();
    assert!((op.try_voltage_named("b").unwrap() - 6.).abs() < 1e-10);
    assert!(op.try_voltage_named("mismatch").unwrap().abs() < 1e-10);
    let ac = engine.run_ac(&deck, &[1e3]).unwrap().pop().unwrap();
    let index = ac
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("mismatch"))
        .unwrap();
    assert!(ac.voltages[index].norm() < 1e-10);
}

#[test]
fn self_sensing_g_keeps_weak_divider_arms_in_dc_and_ac() {
    let engine = Engine::default();
    for (link, sign) in [
        ("G1 a b a b 8Meg", 1.),
        ("G1 a b a b 3Meg", 1.),
        ("G1 b a a b -4Meg M=2", -1.),
        ("G1 a b a b 10", 1.),
    ] {
        for reverse in [false, true] {
            let mut parts = ["V1 in 0 12 AC 12", "R1 in a 1G", link, "R2 b 0 1G"];
            if reverse {
                parts.reverse();
            }
            let deck = Netlist::parse(&format!(
                "self-controlled link\n{}\n.op\n.ac lin 1 1k 1k\n.end",
                parts.join("\n")
            ))
            .unwrap();
            let op = engine.run_dc_op(&deck).unwrap();
            let vb = op.try_voltage_named("b").unwrap();
            let ig = op.branch_current_named("G1").unwrap();
            assert!((vb - 6.).abs() < 1e-7, "{link} V(b)={vb}");
            assert!((ig - sign * 6e-9).abs() < 1e-15, "{link} I(G1)={ig}");
            assert!((op.branch_current_named("V1").unwrap() + sign * ig).abs() < 1e-15);
            let ac = engine.run_ac(&deck, &[1e3]).unwrap().pop().unwrap();
            let b = ac
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("b"))
                .unwrap();
            let g = ac
                .branch_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("G1"))
                .unwrap();
            assert!((ac.voltages[b].re - 6.).abs() < 1e-7 && ac.voltages[b].im.abs() < 1e-12);
            assert!((ac.currents[g].re - sign * 6e-9).abs() < 1e-15);
        }
    }
}

#[test]
fn metered_self_sensing_g_does_not_move_zero_or_external_controlled_sources() {
    let deck = Netlist::parse(
        "metered G link\nV1 in 0 12 AC 12\nR1 in a 1G\nR2 b 0 1G\n\
         Gzero a b a b 0\nG1 a b a b 8Meg\nB1 read 0 V={1G*I(G1)}\n\
         Vctrl c 0 1u\nG2 x 0 c 0 3Meg\nR4 x 0 1\n.op\n.end",
    )
    .unwrap();
    let op = Engine::default().run_dc_op(&deck).unwrap();
    assert!((op.try_voltage_named("b").unwrap() - 6.).abs() < 1e-7);
    assert!((op.try_voltage_named("read").unwrap() - 6.).abs() < 1e-7);
    assert!((op.try_voltage_named("x").unwrap() + 3.).abs() < 1e-9);
}

#[test]
fn promoted_g_retains_its_derivative_and_has_no_thermal_noise() {
    let engine = Engine::default();
    for (sense, gain) in [("a b", "{gm}"), ("b a", "{-gm}")] {
        let deck = Netlist::parse(&format!(
            "noiseless gain\n.param gm=4e6\nV1 in 0 12 AC 12\nR1 in a 1G\n\
             G1 a b {sense} {gain} M=2\nR2 b 0 1G\n.end"
        ))
        .unwrap();
        let b = engine
            .build_circuit(&deck)
            .unwrap()
            .get_node_by_name("b")
            .unwrap();
        let noise = engine
            .run_noise_ports_with_abort(&deck, b, None, &[1e3], 300., &rspice_core::NoAbort)
            .unwrap();
        assert!(
            !noise[0]
                .contributions
                .iter()
                .any(|part| part.identity.device.eq_ignore_ascii_case("G1"))
        );
        let derivative = engine.run_sensitivity(&deck, b, "gm", 4e6, None).unwrap();
        // V(b) = 12 * 1G / (2G + 1/(2*gm)).
        let expected = 12e9 * 2. / (1.0 + 4e9 * 4e6_f64).powi(2);
        assert!(
            (derivative / expected - 1.).abs() < 1e-6,
            "{sense}: {derivative:e}"
        );
    }
}

#[test]
fn ac_series_rc_current_is_independent_of_dc_bias() {
    let engine = Engine::default();
    for bias in [0., 1., -1.] {
        let deck = Netlist::parse(&format!(
            "small AC current\nV1 a 0 {bias} AC 1\nR1 a b 3u\nC1 b 0 1p\n.ac lin 1 14 14\n.end"
        ))
        .unwrap();
        let ac = engine.run_ac(&deck, &[14.]).unwrap().pop().unwrap();
        let current = |name: &str| {
            ac.currents[ac
                .branch_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case(name))
                .unwrap()]
        };
        let wc = std::f64::consts::TAU * 14e-12;
        let x = wc * 3e-6;
        for i in [-current("V1"), current("R1")] {
            assert!(
                (i.re - x * wc / (1. + x * x)).abs() < 1e-18,
                "bias {bias} current {i}"
            );
            assert!((i.im - wc / (1. + x * x)).abs() < 1e-18);
        }
    }
}

#[test]
fn switch_dividers_preserve_weak_loads_in_dc_and_ac() {
    for ratio in [1e6, 4.4e9, 4.6e9, 1e12, 1e15, 1e16, 1e18] {
        for sign in [1., -1.] {
            for reverse in [false, true] {
                let arm = 1e9;
                let link = arm / ratio;
                let source = 12. * sign;
                let mut elements = [
                    format!("V1 in 0 {source} AC 1"),
                    "R1 in a 1G".into(),
                    "S2 a b ctl 0 sw".into(),
                    "R3 b 0 1G".into(),
                    "VC ctl 0 2".into(),
                ];
                if reverse {
                    elements.reverse();
                }
                let deck=Netlist::parse(&format!(
                    "* switch divider\n{}\n.model sw SW(Ron={link} Roff=1T Vt=1)\n.op\n.ac lin 1 1k 1k\n.end",elements.join("\n")
                )).unwrap();
                let engine = Engine::default();
                let op = engine.run_dc_op(&deck).unwrap();
                // A branch appears only above the existing one-ppm risk
                // threshold (a contrast of 1e-6 / f64::EPSILON).
                assert_eq!(
                    op.branch_current_named("S2").is_some(),
                    ratio > 1e-6 / f64::EPSILON
                );
                let gain = arm / (2. * arm + link);
                let want = source / (2. * arm + link);
                let vb = op.try_voltage_named("b").unwrap();
                assert!(
                    (vb / (source * gain) - 1.).abs() < 1e-5,
                    "ratio {ratio:e} V(b)={vb:e}"
                );
                assert!((op.branch_current_named("V1").unwrap() + want).abs() < 1e-13);
                let ac = engine.run_ac(&deck, &[1e3]).unwrap().pop().unwrap();
                let id = ac
                    .node_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case("b"))
                    .unwrap();
                assert!(
                    (ac.voltages[id].re - gain).abs() < 1e-5 && ac.voltages[id].im.abs() < 1e-12
                );
            }
        }
    }
}

#[test]
fn switch_branch_retains_off_leakage_and_on_current_through_transitions() {
    let deck=Netlist::parse(
        "* switched high-contrast link\nV1 in 0 12\nR1 in a 10g\nS2 a b ctl 0 sw\nR3 b 0 10g\n\
        VC ctl 0 PWL(0 0 1n 0 2n 2 3n 2 4n 0)\n.model sw sw(ron=1u roff=1t vt=1 vh=0.1)\n.tran 100p 5n\n.end"
    ).unwrap();
    let result = Engine::default().run_tran(&deck, 5e-9, 1e-10).unwrap();
    let i = result.try_branch_current_waveform_named("S2").unwrap();
    let vin = result.try_branch_current_waveform_named("V1").unwrap();
    let b = result.try_voltage_waveform_named("b").unwrap();
    let mut saw_on = false;
    for (j, &t) in result.time.iter().enumerate() {
        let ron = if (2e-9..=3e-9).contains(&t) {
            saw_on = true;
            1e-6
        } else if !(1e-9..4e-9).contains(&t) {
            1e12
        } else {
            continue;
        };
        let want = 12. / (2e10 + ron);
        assert!(
            (i[j] - want).abs() < 1e-13 && (vin[j] + want).abs() < 1e-13,
            "t={t:e} I(S2)={:e} I(V1)={:e} expected {want:e}",
            i[j],
            vin[j]
        );
        assert!((b[j] / (want * 1e10) - 1.).abs() < 1e-5);
    }
    assert!(saw_on);
}

#[test]
fn a_weak_load_can_promote_a_current_controlled_switch() {
    let deck = Netlist::parse(
        "* current control\nV1 in 0 12 AC 1\nR1 in a 10g\nR3 b 0 10g\n\
         W2 a b VS wm\nVS sense 0 0\nIctl 0 sense 1m\n\
         .model wm CSW(Ron=1u Roff=1t It=.5m)\n.op\n.ac lin 1 1k 1k\n.end",
    )
    .unwrap();
    let engine = Engine::default();
    let dc = engine.run_dc_op(&deck).unwrap();
    assert!((dc.try_voltage_named("b").unwrap() - 6.).abs() < 1e-5);
    assert!((dc.branch_current_named("W2").unwrap() - 6e-10).abs() < 1e-13);
    let ac = engine.run_ac(&deck, &[1e3]).unwrap().pop().unwrap();
    let i = ac
        .branch_names
        .iter()
        .position(|s| s.eq_ignore_ascii_case("W2"))
        .unwrap();
    assert!((ac.currents[i].re - 5e-11).abs() < 1e-14);
}

#[test]
fn weak_switches_are_loads_on_a_strong_resistor_link() {
    for (ctrl, resistance) in [("0", 1e12), ("vin", 1e8)] {
        let deck = Netlist::parse(&format!(
            "* weak switched arms\nV1 vin 0 12 AC 1\nS1 vin a {ctrl} 0 sw\nS3 b 0 {ctrl} 0 sw\n\
             R2 a b 1n\n.model sw SW(Ron=100Meg Roff=1T Vt=5)\n.op\n.ac lin 1 1k 1k\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let op = engine.run_dc_op(&deck).unwrap();
        assert!(
            (op.try_voltage_named("b").unwrap() - 6.).abs() < 1e-5,
            "{ctrl}"
        );
        assert!((op.branch_current_named("R2").unwrap() - 6. / resistance).abs() < 1e-13);
        let ac = engine.run_ac(&deck, &[1e3]).unwrap().pop().unwrap();
        let n = ac
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("b"))
            .unwrap();
        assert!((ac.voltages[n].re - 0.5).abs() < 1e-5 && ac.voltages[n].im.abs() < 1e-12);
    }
}

#[test]
fn dependent_loads_preserve_current_balance_across_a_strong_link() {
    for sign in [1., -1.] {
        let source = format!("V1 vin 0 {sign}");
        let constant = format!("B1 a 0 I={sign}n");
        let independent = format!("I1 a 0 {sign}n");
        for load in [
            &*independent,
            "G1 a 0 vin 0 1n",
            &*constant,
            "B1 a 0 I=1n*V(vin)",
            "B1 a 0 I=1n*V(a)",
        ] {
            for reverse in [false, true] {
                let mut elements = [&source, "R2 vin a 1n", load];
                if reverse {
                    elements.reverse();
                }
                let deck = Netlist::parse(&format!(
                    "* controlled load\n{}\n.save V(a) I(V1) I(R2)\n.op\n.end",
                    elements.join("\n")
                ))
                .unwrap();
                let result = Engine::default().run_dc_op(&deck).unwrap();
                let expected = sign * 1e-9;
                let source_current = result.branch_current_named("V1").unwrap();
                assert!(
                    (source_current + expected).abs() < 1e-13,
                    "{load} I(V1)={source_current:e}"
                );
                let link = result.branch_current_named("R2").unwrap();
                assert!((link - expected).abs() < 1e-13, "{load} I(R2)={link:e}");
            }
        }
    }
}

#[test]
fn a_generated_common_mode_cannot_hide_behavioral_current_across_a_chain() {
    // A reverse-biased junction is not a guaranteed passive return.
    let divider = "R6 in sense 1k\nR7 sense 0 1k\nE1 rail 0 sense 0 200Meg";
    for sign in [-1., 1.] {
        let reverse = if sign > 0. { "0 z" } else { "z 0" };
        let clamp = format!("{divider}\nD1 {reverse} dm\n.model dm D(Is=1e-20)\n.options gmin=0");
        for driver in ["E1 rail 0 in 0 100Meg", divider, clamp.as_str()] {
            let deck = Netlist::parse(&format!(
                "* amplified common mode\nV1 in 0 {sign}\n{driver}\n\
             R1 rail x 1\nR2 x y 1\nR3 y z 1\nB1 z 0 I=1n*V(in)\n\
             V2 other 0 5\nR4 other foo 1\nR5 foo 0 1\n.op\n.end"
            ))
            .unwrap();
            let timings = std::sync::Arc::new(rspice_core::config::PhaseTimings::default());
            let engine = Engine::new(rspice_core::engine::SimulationConfig {
                phase_timings: Some(timings.clone()),
                ..Default::default()
            });
            let op = engine.run_dc_op(&deck).unwrap();
            assert_eq!(timings.take().operating_points, 1);
            let delivered = op.branch_current_named("E1").unwrap();
            assert!(
                (delivered + sign * 1e-9).abs() < 1e-13,
                "group KCL failed, I(E1)={delivered:e}"
            );
            for name in ["R1", "R2", "R3"] {
                assert!(
                    (op.try_dc_observable_named(&format!("I({name})")).unwrap() + delivered).abs()
                        < 1e-13,
                    "{name}"
                );
            }
            assert!(op.branch_current_named("R4").is_none());
        }
    }
}

#[test]
fn ordinary_voltage_dividers_and_unrelated_current_loads_keep_nodal_resistors() {
    let deck = Netlist::parse(
        "groups\nV1 in 0 1\nE1 rail 0 in 0 1\nR1 rail p 1k\nR2 p 0 1k\nI1 p 0 1n\n\
         R3 in q 1k\nI2 q 0 1n\n.end",
    )
    .unwrap();
    assert_eq!(
        Engine::default()
            .build_circuit(&deck)
            .unwrap()
            .num_branches(),
        2
    );
}

#[test]
fn a_driven_voltage_gain_preserves_link_currents_through_a_ramp() {
    // There is no high DC bias or AC magnitude in these decks. The
    // waveforms alone must qualify the links before the transient starts.
    for drive in ["V1 in 0 PWL(0 0 1u 1)", "V1 0 in PWL(0 0 1u -1)"] {
        for gain in [
            "E1 rail 0 0 in -100Meg",
            "E1 high 0 in 0 100Meg\nVM high rail 0",
            "B2 rail 0 V=100Meg*V(in)",
            "B2 rail 0 V={100Meg*V(in)^2}",
            "B2 rail 0 V={1e14*time}",
            "RD1 in d 1k\nRD2 d 0 1k\nE1 rail 0 d 0 200Meg",
            "E1 rail 0 in 0 100Meg\nD1 0 z dm\n.model dm D(Is=1e-20)\n.options gmin=0",
            "G1 0 rail in 0 100Meg\nRg rail 0 1",
        ] {
            let deck = Netlist::parse(&format!(
                "generated ramp\n{drive}\n{gain}\nR1 rail x 1\nR2 x z 1\nB1 z 0 I=1n*V(in)\n.end"
            ))
            .unwrap();
            let run = Engine::default().run_tran(&deck, 1e-6, 50e-9).unwrap();
            for link in ["R1", "R2"] {
                let current = run.try_branch_current_waveform_named(link).unwrap();
                for (&t, &value) in run.time.iter().zip(current) {
                    assert!(
                        (value - 1e-3 * t).abs() < 1e-13,
                        "{drive} {gain} {link} {t} {value}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_grounded_divider_still_supplies_a_weak_load_at_the_end_of_a_chain() {
    for source in [
        "E1 rail 0 in 0 100Meg",
        "G1 0 rail in 0 100Meg\nR0 rail 0 1",
    ] {
        let deck = Netlist::parse(&format!(
            "loaded tap\nV1 in 0 PWL(0 0 1u 1)\n{source}\n\
             R1 rail x 1\nR2 x y 1\nR3 y z 1\nR4 x 0 1\nB1 z 0 I=1n*V(in)\n\
             R5 x a 1k\nR6 a b 1k\nR7 b 0 1k\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let circuit = engine.build_circuit(&deck).unwrap();
        // The ordinary divider arms do not need branch rows.
        assert_eq!(
            circuit.num_branches(),
            if source.starts_with('E') { 4 } else { 3 }
        );
        let trace = engine.run_tran(&deck, 1e-6, 50e-9).unwrap();
        for link in ["R2", "R3"] {
            let current = trace.try_branch_current_waveform_named(link).unwrap();
            for (&t, &value) in trace.time.iter().zip(current) {
                assert!(
                    (value - 1e-3 * t).abs() < 1e-13,
                    "{source} {link} {t} {value}"
                );
            }
        }
    }
}

#[test]
fn a_circulating_load_is_visible_even_when_the_group_draws_no_current() {
    // No net current crosses the group boundary. Each one-ohm drop is
    // below an ulp at the generated common mode.
    for (terminals, sign) in [("z x", 1.), ("x z", -1.)] {
        let deck = Netlist::parse(&format!(
            "internal load\nV1 in 0 1\nE1 rail 0 in 0 100Meg\n\
             R1 rail x 1\nR2 x y 1\nR3 y z 1\nB1 {terminals} I=1n*V(in)\n.end"
        ))
        .unwrap();
        let point = Engine::default().run_dc_op(&deck).unwrap();
        assert!(point.branch_current_named("E1").unwrap().abs() < 1e-13);
        for link in ["I(R2)", "I(R3)"] {
            let current = point.try_dc_observable_named(link).unwrap();
            assert!((current - sign * 1e-9).abs() < 1e-13, "{link} {current}");
        }
    }
}

#[test]
fn opposing_sources_do_not_hide_circulating_link_current() {
    for pair in ["B2 z x I=100\nI1 x z 100", "I1 z x 100\nB2 x z I=100"] {
        let deck = Netlist::parse(&format!(
            "net load\nV1 in 0 1\nRD1 in d 1k\nRD2 d 0 1k\nE1 rail 0 d 0 200Meg\n\
             R1 rail x 1\nR2 x y 1\nR3 y z 1\nB1 z x I=1n*V(in)\n{pair}\n\
             D1 0 z dm\n.model dm D(Is=1e-20)\n.options gmin=0\n.end"
        ))
        .unwrap();
        let point = Engine::default().run_dc_op(&deck).unwrap();
        assert!(point.branch_current_named("E1").unwrap().abs() < 1e-13);
        for link in ["I(R2)", "I(R3)"] {
            let current = point.try_dc_observable_named(link).unwrap();
            assert!((current - 1e-9).abs() < 1e-13, "{pair} {link} {current}");
        }
    }
}

#[test]
fn dc_reconditioning_keeps_the_sweep_layout_and_both_current_controls() {
    for driver in [
        "E1 rail 0 in 0 100Meg",
        "B2 rail 0 V=100Meg*V(in)",
        "E1 rail 0 d 0 200Meg\nRD1 in d 1k\nRD2 d 0 1k\nD1 0 z dm\n.model dm D(Is=1e-20)\n.options gmin=0",
        "B2 rail 0 V=200Meg*V(d)\nRD1 in d 1k\nRD2 d 0 1k\nD1 0 z dm\n.model dm D(Is=1e-20)\n.options gmin=0",
    ] {
        let source = driver.split_whitespace().next().unwrap();
        let deck = Netlist::parse(&format!(
            "* late generated common mode\nV1 in 0 0\n{driver}\n\
             R1 rail x 1\nR2 x y 1\nR3 y z 1\nB1 z 0 I=1n*V(in)\n\
             V2 other 0 5\nR4 other foo 0\nR5 foo 0 1k\n\
             F1 o1 0 R4 2\nF2 o2 0 R4 -1\nR6 o1 0 1k\nR7 o2 0 1k\n\
             .save I(R1) I(R3) I(R4) I(R5) V(o1) V(o2)\n.dc V1 0 2 1\n.end"
        ))
        .unwrap();
        let points = Engine::default()
            .run_dc_sweep(&deck, "V1", 0., 2., 1.)
            .unwrap();
        assert_eq!(points.len(), 3);
        let kept = Engine::default()
            .run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
                &deck,
                "V1",
                &rspice_core::netlist::DcSweepSpec::linear(0., 2., 1.),
                None,
                &rspice_core::NoAbort,
            )
            .unwrap();
        assert_eq!(kept.len(), points.len());
        for ((v, op), saved) in points.iter().zip(&kept) {
            for name in ["I(R1)", "I(R3)", "I(R4)", "I(R5)"] {
                assert_eq!(
                    op.try_dc_observable_named(name),
                    saved.result.try_dc_observable_named(name)
                );
            }
            assert_eq!(op.branch_names, points[0].1.branch_names);
            assert_eq!(op.branch_names.len(), op.branch_currents.len());
            let want = 1e-9 * v;
            assert!((op.branch_current_named(source).unwrap() + want).abs() < 1e-13);
            for name in ["I(R1)", "I(R2)", "I(R3)"] {
                assert!(
                    (op.try_dc_observable_named(name).unwrap() - want).abs() < 1e-13,
                    "{source}, {v} {name}"
                );
            }
            assert!((op.branch_current_named("R4").unwrap() - 5e-3).abs() < 1e-12);
            assert!((op.try_dc_observable_named("I(R5)").unwrap() - 5e-3).abs() < 1e-12);
            assert!((op.try_voltage_named("o1").unwrap() + 10.).abs() < 1e-10);
            assert!((op.try_voltage_named("o2").unwrap() - 5.).abs() < 1e-10);
        }
    }
}

#[test]
fn generated_voltage_can_obscure_an_independent_current_load() {
    for links in [1, 2, 3] {
        let mut text = "* amplified drive\nV1 in 0 1\nE1 x0 0 in 0 100Meg\n".to_owned();
        for i in 1..=links {
            text.push_str(&format!("R{i} x{} x{i} 1\n", i - 1));
        }
        text.push_str(&format!("I1 x{links} 0 1n\n.op\n.end"));
        let deck = Netlist::parse(&text).unwrap();
        let op = Engine::default().run_dc_op(&deck).unwrap();
        assert!((op.branch_current_named("E1").unwrap() + 1e-9).abs() < 1e-13);
        for i in 1..=links {
            let current = op.try_dc_observable_named(&format!("I(R{i})")).unwrap();
            assert!(
                (current - 1e-9).abs() < 1e-13,
                "{links} links I(R{i})={current:e}"
            );
        }
    }
}
