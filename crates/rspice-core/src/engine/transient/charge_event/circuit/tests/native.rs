use super::*;

mod current_coupling;

/// The forward current of the only transistor at `state`.
fn forward_current(sampler: &PreparedEventCircuit<'_>, state: &[Value]) -> Value {
    let model = &sampler.models()[0];
    model
        .legacy_forward_transport_branch(&model.mna_internal_state_at_solution(state))
        .unwrap()
        .current
}

/// A network that has settled at a forward current.
fn settled(value: Value) -> [Option<DelayedCurrent>; 1] {
    [Some(DelayedCurrent { value, rate: 0.0 })]
}

#[test]
fn dependent_flux_keeps_every_original_storage_and_voltage_audit() {
    let (circuit, incoming) = dc(
        "dependent flux audits\nV1 in 0 DC .5 PWL(0 .5 1 .5 1 1)\nR1 in a 1\nL1 a 0 1\nL2 b 0 4\nR2 b 0 4\nK1 L1 L2 1\n.end\n",
    );
    let options = options();
    let mut sampler =
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
    let topology = sampler
        .topology(1.0, SourceTimeSide::RightLimit, &options, &NoAbort)
        .unwrap();
    let left = sampler
        .sample(
            1.0,
            SourceTimeSide::LeftLimit,
            &incoming,
            &[],
            &options,
            &NoAbort,
        )
        .unwrap();
    let second = circuit.num_nodes() + circuit.inductors.branch_indices[1] - 1;
    let mut inconsistent = left.q.values.clone();
    inconsistent[second] += 0.01;
    let failure = topology
        .solve(
            &incoming,
            &inconsistent,
            &options,
            &NoAbort,
            |state, abort| {
                sampler.sample(1.0, SourceTimeSide::RightLimit, state, &[], &options, abort)
            },
        )
        .err()
        .unwrap();
    assert!(
        failure
            .to_string()
            .contains("branch flux conservation failed"),
        "{failure}"
    );
    // Simulate a constitutive derivative violating the prepared constant-flux
    // contract. Replacing its row in the square solve must not hide the fault.
    let failure = topology
        .solve(
            &incoming,
            &left.q.values,
            &options,
            &NoAbort,
            |state, abort| {
                let mut sample =
                    sampler.sample(1.0, SourceTimeSide::RightLimit, state, &[], &options, abort)?;
                sample.q.rows[second][0].1 *= 1.25;
                Ok(sample)
            },
        )
        .err()
        .unwrap();
    assert!(
        failure
            .to_string()
            .contains("finite-flux voltage equation failed"),
        "{failure}"
    );
}

#[test]
fn prepared_event_circuit_solves_biased_gp_jump_with_canonical_rbi_ports() {
    for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
        let (circuit, incoming) = dc(&format!(
            "biased GP jump\nVc c 0 {}\nVb b 0 DC {} PWL(0 {} 1 {} 1 {})\nVe e 0 0\nQ1 c b e qm\n.model qm {kind}(IS=1e-16 BF=100 BR=2 VAF=20 VAR=10 IKF=.01 IKR=.02 TF=1n PTF=30 CJE=1p CJC=.2p RB=100 RBM=20 IRB=1e-5 RC=2 RE=1)\n.end\n",
            2.0 * polarity,
            0.6 * polarity,
            0.6 * polarity,
            0.6 * polarity,
            0.64 * polarity
        ));
        let options = options();
        let original = &circuit.bjts.devices[0];
        assert!(original.mna_promoted() && original.needs_mna_rbi_branch());
        let before = original.accepted_nonlinear_checkpoint().unwrap();
        let mut sampler =
            PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
        let forward = forward_current(&sampler, &incoming);
        assert!(forward.abs() > 1e-8);
        let delayed = settled(forward);
        let left = sampler
            .sample(
                1.0,
                SourceTimeSide::LeftLimit,
                &incoming,
                &delayed,
                &options,
                &NoAbort,
            )
            .unwrap();
        // Independent DC residual includes finite ideal-source currents.
        let sources = sampler
            .topology(1.0, SourceTimeSide::LeftLimit, &options, &NoAbort)
            .unwrap();
        for row in 0..circuit.num_nodes() {
            let mut residual = left.f.values[row];
            for source in &sources.sources {
                if source.positive == row + 1 {
                    residual += incoming[source.branch];
                }
                if source.negative == row + 1 {
                    residual -= incoming[source.branch];
                }
            }
            assert!(
                residual.abs() < 1e-11,
                "biased DC KCL row {row}: {residual:e}"
            );
        }
        let topology = sampler
            .topology(1.0, SourceTimeSide::RightLimit, &options, &NoAbort)
            .unwrap();
        let outgoing = topology
            .solve(&incoming, &left.q.values, &options, &NoAbort, |state, _| {
                sampler.sample(
                    1.0,
                    SourceTimeSide::RightLimit,
                    state,
                    &delayed,
                    &options,
                    &NoAbort,
                )
            })
            .unwrap();
        let b = circuit.get_node_by_name("b").unwrap() - 1;
        close(outgoing.solution[b], 0.64 * polarity, 1e-12);
        assert_eq!(original.accepted_nonlinear_checkpoint().unwrap(), before);
    }
}

fn dc(text: &str) -> (crate::CircuitData, Vec<Value>) {
    let deck = crate::Netlist::parse(text).unwrap();
    let mut engine = crate::Engine::default();
    let c = &mut engine.config.convergence_config;
    c.gmin_target = 0.0;
    c.junction_gmin_target = 0.0;
    c.voltage_reltol = 1e-11;
    c.voltage_abstol = 1e-11;
    c.current_abstol = 1e-13;
    c.residual_reltol = 1e-11;
    let mut circuit = engine.build_circuit(&deck).unwrap();
    let mut matrix = engine.build_matrix(&circuit).unwrap();
    circuit.link_indices(&matrix);
    let solution = engine
        .solve_dc_operating_point(&deck, &mut circuit, &mut matrix)
        .unwrap();
    (circuit, solution)
}

fn bug805(text: &str) {
    // Execute each original source deck through the production builder and
    // DC owner. This proves the start event, not its 80-us delayed trajectory.
    let (circuit, incoming) = dc(text);
    assert_eq!(circuit.bjts.len(), 1);
    let model = &circuit.bjts.devices[0];
    assert!(model.mna_promoted() && model.needs_mna_rbi_branch());
    let before = model.accepted_nonlinear_checkpoint().unwrap();
    let delay = model.legacy_excess_phase_delay();
    close(delay, 1.487_816_392_838_078e-10, 1e-25);
    let options = options();
    let mut sampler =
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
    let forward = forward_current(&sampler, &incoming);
    let delayed = settled(forward);
    let left = sampler
        .sample(
            0.0,
            SourceTimeSide::LeftLimit,
            &incoming,
            &delayed,
            &options,
            &NoAbort,
        )
        .unwrap();
    for row in 0..circuit.num_nodes() {
        let source_current: Value = circuit
            .voltage_sources
            .branch_indices
            .iter()
            .enumerate()
            .map(|(index, ordinal)| {
                let sign = Value::from(circuit.voltage_sources.node_pos[index] == row + 1)
                    - Value::from(circuit.voltage_sources.node_neg[index] == row + 1);
                sign * incoming[circuit.num_nodes() + ordinal - 1]
            })
            .sum();
        assert!(
            (left.f.values[row] + source_current).abs() < 1e-11,
            "DC KCL row {row}"
        );
    }
    let topology = sampler
        .topology(0.0, SourceTimeSide::RightLimit, &options, &NoAbort)
        .unwrap();
    let (p, n) = sampler.models()[0]
        .legacy_forward_transport_nodes()
        .unwrap();
    assert_eq!(
        topology.current_jump_coupling(p, n).unwrap(),
        CurrentJumpCoupling::Cancels
    );
    let outgoing = topology
        .solve(&incoming, &left.q.values, &options, &NoAbort, |state, _| {
            sampler.sample(
                0.0,
                SourceTimeSide::RightLimit,
                state,
                &delayed,
                &options,
                &NoAbort,
            )
        })
        .unwrap();
    for (left, right) in incoming[..circuit.num_nodes()]
        .iter()
        .zip(&outgoing.solution)
    {
        close(*right, *left, 1e-10);
    }
    let collector = circuit.get_node_by_name("q2c").unwrap() - 1;
    close(
        outgoing.coordinate_rates[collector].unwrap(),
        7.4 / 5e-9,
        1e-5,
    );
    assert!(outgoing.source_impulses.iter().all(|q| q.abs() < 1e-23));
    assert_eq!(model.accepted_nonlinear_checkpoint().unwrap(), before);
}

#[test]
fn prepared_event_circuit_bug805_original_alias_1_startup() {
    bug805(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/xyce/Netlists/Certification_Tests/BUG_805/colpitts_osc1.cir"
    )));
}
#[test]
fn prepared_event_circuit_bug805_original_alias_2_startup() {
    bug805(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/xyce/Netlists/Certification_Tests/BUG_805/colpitts_osc2.cir"
    )));
}
#[test]
fn prepared_event_circuit_bug805_original_alias_3_startup() {
    bug805(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/xyce/Netlists/Certification_Tests/BUG_805/colpitts_osc3.cir"
    )));
}

#[test]
fn prepared_event_circuit_gp_uses_held_physical_jacobian_on_both_sides() {
    for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
        let (circuit, mut state) = dc(&format!(
            "held GP event\nVc c 0 {}\nVb b 0 {}\nVe e 0 0\nQ1 c b e qm\n.model qm {kind}(IS=1e-16 BF=100 VAF=20 TF=1n PTF=30 CJE=1p CJC=.2p)\n.end\n",
            2.0 * polarity,
            0.6 * polarity
        ));
        let options = options();
        let original = &circuit.bjts.devices[0];
        let before = original.accepted_nonlinear_checkpoint().unwrap();
        let mut sampler =
            PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
        let b = circuit.get_node_by_name("b").unwrap() - 1;
        let c = circuit.get_node_by_name("c").unwrap() - 1;
        let mut forward_at = |base| {
            state[b] = polarity * base;
            forward_current(&sampler, &state)
        };
        let earlier = forward_at(0.6);
        let present = forward_at(0.64);
        let rate = 2.5 * earlier;
        let delayed = [Some(DelayedCurrent {
            value: earlier,
            rate,
        })];
        let time = 1e-9;
        let mut quasistatic = EventSample::new(state.len(), &options).unwrap();
        sampler.models[0].stamp_periodic_fq(&state, &mut quasistatic.f, &mut quasistatic.q);
        for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
            let sample = sampler
                .sample(time, side, &state, &delayed, &options, &NoAbort)
                .unwrap();
            close(
                sample.f.values[c] - quasistatic.f.values[c],
                earlier - present,
                1e-16,
            );
            close(sample.f_time[c], rate, 1e-20);
            // The delayed current is held, so the prompt one and its
            // derivatives cancel out of the collector equation.
            let step = 1e-7;
            let mut plus = state.clone();
            let mut minus = state.clone();
            plus[b] += step;
            minus[b] -= step;
            let fp = sampler
                .sample(time, side, &plus, &delayed, &options, &NoAbort)
                .unwrap()
                .f
                .values[c];
            let fm = sampler
                .sample(time, side, &minus, &delayed, &options, &NoAbort)
                .unwrap()
                .f
                .values[c];
            close(entry(&sample.f, c, b), (fp - fm) / (2.0 * step), 1e-9);
        }
        assert_eq!(original.accepted_nonlinear_checkpoint().unwrap(), before);
        assert!(
            sampler
                .sample(
                    time,
                    SourceTimeSide::RightLimit,
                    &state,
                    &[None],
                    &options,
                    &NoAbort
                )
                .is_err()
        );
    }
}

#[test]
fn native_diode_event_sampler_retains_complete_canonical_fq_without_mutation() {
    for dialect in [
        crate::SpiceDialect::Ngspice,
        crate::SpiceDialect::Xyce,
        crate::SpiceDialect::BestAvailable,
    ] {
        let engine =
            crate::Engine::new(crate::SimulationConfig::default().with_spice_dialect(dialect));
        let deck = crate::Netlist::parse("diode sampler\nV1 a 0 0\nV2 k 0 0\nD1 a k dm AREA=2 M=3 PJ=4\n.model dm D(IS=1e-16 N=1.2 ISR=1e-13 NR=2 IKF=1m IKR=2m JSW=2e-14 NS=1.5 IKP=.5m JTUN=1e-18 JTUNSW=2e-18 NTUN=2 CJO=1p VJ=.8 M=.4 FC=.5 CJSW=.2p VJSW=.7 MJSW=.3 FCS=.4 TT=.2n BV=3 IBV=1m)\n.end\n").unwrap();
        let circuit = engine.build_circuit(&deck).unwrap();
        let diode = &circuit.diodes.devices[0];
        let before = diode.accepted_nonlinear_checkpoint().unwrap();
        let a = diode.node_anode - 1;
        let k = diode.node_cathode - 1;
        let opts = options();
        let mut sampler =
            PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &opts, &NoAbort).unwrap();
        for voltage in [-3.05, -0.2, 0.05, 0.35, 0.65] {
            let mut state = vec![0.0; circuit.matrix_size()];
            state[a] = voltage + 0.125;
            state[k] = 0.125;
            let voltage = state[a] - state[k];
            let sample = sampler
                .sample(
                    0.0,
                    SourceTimeSide::RightLimit,
                    &state,
                    &[],
                    &opts,
                    &NoAbort,
                )
                .unwrap();
            let (f, g) = diode.stamped_current_and_conductance(voltage);
            let (q, c) = diode.junction_charge_and_capacitance(voltage);
            for (stamp, value, slope) in [(&sample.f, f, g), (&sample.q, q, c)] {
                assert_eq!(stamp.values[a], value);
                assert_eq!(stamp.values[k], -value);
                assert_eq!(entry(stamp, a, a), slope);
                assert_eq!(entry(stamp, a, k), -slope);
                assert_eq!(entry(stamp, k, a), -slope);
                assert_eq!(entry(stamp, k, k), slope);
            }
        }
        assert_eq!(diode.accepted_nonlinear_checkpoint().unwrap(), before);
        drop(sampler);
        let mut unprepared = circuit.clone();
        unprepared.diodes.devices[0].rs = 1.0;
        let error = PreparedEventCircuit::for_finite_voltages(&unprepared, 1e-20, &opts, &NoAbort)
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("unprepared series-resistance node")
        );
    }
}
