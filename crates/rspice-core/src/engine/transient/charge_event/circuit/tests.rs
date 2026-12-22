use super::*;
use crate::abort_signal::NoAbort;
use rspice_veriloga_runtime::transport_delay::{DelayCheckpoint, DelayConfiguration};

mod behavioral;
mod controlled;
mod native;
mod transmission_line;

fn options() -> EventOptions {
    EventOptions {
        limits: ResourceLimits::default(),
        solver: SolverOptions::default(),
        nodal_gmin: 0.0,
        iterations: 80,
        backtracks: 32,
        voltage_tolerance: 1e-11,
        current_tolerance: 1e-13,
        charge_tolerance: 1e-25,
        relative_tolerance: 1e-11,
        compiled: Default::default(),
    }
}

fn build(text: &str) -> crate::CircuitData {
    let deck = crate::Netlist::parse(text).unwrap();
    crate::Engine::default().build_circuit(&deck).unwrap()
}

fn close(actual: Value, expected: Value, absolute: Value) {
    assert!(
        (actual - expected).abs() <= absolute + 1e-10 * expected.abs(),
        "{actual:e} != {expected:e}"
    );
}

#[test]
fn event_flux_tolerance_controls_native_linkage_conservation() {
    let deck = crate::Netlist::parse(
        "flux conservation scale\nV1 s 0 0\nR1 s n 4\nL1 n 0 .5\n.options eventfluxtol=1e-8\n.end\n",
    )
    .unwrap();
    let engine = crate::Engine::default().resolved_for_netlist(&deck);
    let circuit = engine.build_circuit(&deck).unwrap();
    let mut options = options();
    options.current_tolerance = 1e-8;
    options.voltage_tolerance = 1e-6;
    let incoming = vec![0.0; circuit.matrix_size()];
    let l = circuit.num_nodes() + circuit.inductors.branch_indices[0] - 1;
    let mut incoming_q = incoming.clone();
    // An independently prescribed incoming linkage differs from the trial's
    // zero linkage by 1e-10 Wb-turn. The permitted flux residual must decide
    // whether a continuous limit can keep that trial unchanged.
    incoming_q[l] = 1e-10;
    for (absolute, admitted) in [
        (engine.config().transient_event_flux_abstol, true),
        (1e-12, false),
    ] {
        let mut sampler =
            PreparedEventCircuit::for_finite_voltages(&circuit, absolute, &options, &NoAbort)
                .unwrap();
        let topology = sampler
            .topology(0.0, SourceTimeSide::RightLimit, &options, &NoAbort)
            .unwrap();
        let result =
            topology.solve_continuous(&incoming, &incoming_q, &options, &NoAbort, |state, _| {
                sampler.sample(
                    0.0,
                    SourceTimeSide::RightLimit,
                    state,
                    &[],
                    &options,
                    &NoAbort,
                )
            });
        assert_eq!(result.is_ok(), admitted);
        if !admitted {
            let repaired = topology
                .solve(&incoming, &incoming_q, &options, &NoAbort, |state, _| {
                    sampler.sample(
                        0.0,
                        SourceTimeSide::RightLimit,
                        state,
                        &[],
                        &options,
                        &NoAbort,
                    )
                })
                .unwrap();
            // Q=-L*I and L=0.5 H determine this current independently.
            close(repaired.solution[l], -2e-10, 1e-20);
        }
    }
}

fn entry(stamp: &EventStamp, row: usize, column: usize) -> Value {
    stamp.rows[row]
        .iter()
        .filter(|(c, _)| *c == column)
        .map(|(_, value)| value)
        .sum()
}

#[test]
fn prepared_event_circuit_solves_rlc_jump_and_sided_source_rates() {
    let circuit = build(
        "RLC source event\nV1 s 0 PWL(0 0 1 0 1 2 2 4)\nR1 s n 4\nL1 n 0 .5\nC1 s 0 3u\nI1 0 s PWL(0 0 1 0 1 .01 2 .02)\n.end\n",
    );
    let options = options();
    let mut sampler =
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
    let incoming = vec![0.0; circuit.matrix_size()];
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
    let topology = sampler
        .topology(1.0, SourceTimeSide::RightLimit, &options, &NoAbort)
        .unwrap();
    let outgoing = topology
        .solve(&incoming, &left.q.values, &options, &NoAbort, |state, _| {
            sampler.sample(
                1.0,
                SourceTimeSide::RightLimit,
                state,
                &[],
                &options,
                &NoAbort,
            )
        })
        .unwrap();
    let s = circuit.get_node_by_name("s").unwrap() - 1;
    let n = circuit.get_node_by_name("n").unwrap() - 1;
    let l = circuit.num_nodes() + circuit.inductors.branch_indices[0] - 1;
    let v = circuit.num_nodes() + circuit.voltage_sources.branch_indices[0] - 1;
    close(outgoing.solution[s], 2.0, 1e-12);
    close(outgoing.solution[n], 2.0, 1e-12);
    close(outgoing.solution[l], 0.0, 1e-14);
    close(outgoing.solution[v], 0.01 - 6e-6, 1e-14);
    close(outgoing.source_impulses[0], -6e-6, 1e-18);
    close(outgoing.coordinate_rates[s].unwrap(), 2.0, 1e-12);
    close(outgoing.coordinate_rates[n].unwrap(), -14.0, 1e-12);
    close(outgoing.coordinate_rates[l].unwrap(), 4.0, 1e-12);
    let right = sampler
        .sample(
            1.0,
            SourceTimeSide::RightLimit,
            &outgoing.solution,
            &[],
            &options,
            &NoAbort,
        )
        .unwrap();
    close(left.f_time[s], 0.0, 0.0);
    close(right.f_time[s], -0.01, 1e-15);
}

#[test]
fn a_source_corner_landed_ulps_later_keeps_its_incoming_slope() {
    // A triangle peaks at 3 s. A line arrival that rounds up lands the
    // event a unit in the last place later, where the source already falls.
    let circuit = build(
        "landed corner\nV1 a 0 PULSE(0 2 0 3 3 0 6)\nI1 0 b PULSE(0 2 0 3 3 0 6)\nR1 a 0 1\nR2 b 0 1\n.end\n",
    );
    let options = options();
    let mut sampler =
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
    let landing = 3.0_f64.next_up();
    let zeros = vec![0.0; circuit.matrix_size()];
    let rates = |sampler: &mut PreparedEventCircuit<'_>, side| {
        let topology = sampler.topology(landing, side, &options, &NoAbort).unwrap();
        let state = topology
            .solve(&zeros, &zeros, &options, &NoAbort, |state, abort| {
                sampler.sample(landing, side, state, &[], &options, abort)
            })
            .unwrap();
        ["a", "b"].map(|node| {
            state.coordinate_rates[circuit.get_node_by_name(node).unwrap() - 1].unwrap()
        })
    };
    let check = |rates: [Value; 2], slope: Value| {
        for rate in rates {
            close(rate, slope, 1e-12);
        }
    };
    let (rise, fall) = (2.0 / 3.0, -2.0 / 3.0);
    for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
        check(rates(&mut sampler, side), fall);
    }
    sampler.set_incoming_source_clocks(vec![
        (PhysicalSourceOwner::Voltage(0), 3.0),
        (PhysicalSourceOwner::Current(0), 3.0),
    ]);
    check(rates(&mut sampler, SourceTimeSide::LeftLimit), rise);
    check(rates(&mut sampler, SourceTimeSide::RightLimit), fall);
}

#[test]
fn prepared_event_circuit_owns_zero_resistor_current_once() {
    let circuit = build("zero resistor\nV1 a 0 PWL(0 0 1 0 1 2)\nR0 a b 0\nR1 b 0 100\n.end\n");
    assert_eq!(circuit.resistor_branches.len(), 1);
    let options = options();
    let mut sampler =
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
    let topology = sampler
        .topology(1.0, SourceTimeSide::RightLimit, &options, &NoAbort)
        .unwrap();
    let zeros = vec![0.0; circuit.matrix_size()];
    let outgoing = topology
        .solve(&zeros, &zeros, &options, &NoAbort, |state, _| {
            sampler.sample(
                1.0,
                SourceTimeSide::RightLimit,
                state,
                &[],
                &options,
                &NoAbort,
            )
        })
        .unwrap();
    let b = circuit.get_node_by_name("b").unwrap() - 1;
    let r = circuit.num_nodes() + circuit.resistor_branches.branch_indices[0] - 1;
    let v = circuit.num_nodes() + circuit.voltage_sources.branch_indices[0] - 1;
    close(outgoing.solution[b], 2.0, 1e-12);
    close(outgoing.solution[r], 0.02, 1e-14);
    close(outgoing.solution[v], -0.02, 1e-14);
    assert!(outgoing.source_impulses.iter().all(|value| *value == 0.0));
}

fn coupled(k: Value) -> crate::CircuitData {
    build(&format!(
        "coupled event\nV1 a 0 1\nV2 b 0 0\nL1 a 0 2\nL2 b 0 8\nK1 L1 L2 {k}\n.end\n"
    ))
}

#[test]
fn prepared_event_circuit_stamps_each_authored_mutual_overlay_once() {
    for k in [0.5, -0.5] {
        let circuit = coupled(k);
        let options = options();
        let mut sampler =
            PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
        let a = circuit.num_nodes() + circuit.inductors.branch_indices[0] - 1;
        let b = circuit.num_nodes() + circuit.inductors.branch_indices[1] - 1;
        let mut state = vec![0.0; circuit.matrix_size()];
        state[a] = 0.3;
        state[b] = -0.1;
        let sample = sampler
            .sample(
                0.0,
                SourceTimeSide::RightLimit,
                &state,
                &[],
                &options,
                &NoAbort,
            )
            .unwrap();
        let m = k * 4.0;
        close(sample.q.values[a], -2.0 * 0.3 + m * 0.1, 1e-14);
        close(sample.q.values[b], 8.0 * 0.1 - m * 0.3, 1e-14);
        close(entry(&sample.q, a, b), -m, 0.0);
        close(entry(&sample.q, b, a), -m, 0.0);
        let topology = sampler
            .topology(0.0, SourceTimeSide::RightLimit, &options, &NoAbort)
            .unwrap();
        let outgoing = topology
            .solve(&state, &sample.q.values, &options, &NoAbort, |state, _| {
                sampler.sample(
                    0.0,
                    SourceTimeSide::RightLimit,
                    state,
                    &[],
                    &options,
                    &NoAbort,
                )
            })
            .unwrap();
        close(outgoing.solution[a], 0.3, 1e-13);
        close(outgoing.solution[b], -0.1, 1e-13);
        close(
            outgoing.coordinate_rates[a].unwrap(),
            8.0 / (16.0 - m * m),
            1e-13,
        );
        close(
            outgoing.coordinate_rates[b].unwrap(),
            -m / (16.0 - m * m),
            1e-13,
        );
    }
}

#[test]
fn prepared_event_circuit_refuses_mismatched_coupling_identity_and_coefficients() {
    for mutation in 0..8 {
        let mut circuit = coupled(0.5);
        match mutation {
            0 => circuit.coupled_inductor_pairs[0].device.m = 2.1,
            1 => circuit.coupled_inductor_pairs[0].device.k = -0.5,
            2 => circuit.coupled_inductor_pairs[0].device.node1_pos = 0,
            3 => circuit.coupled_inductor_pairs[0].device.name = "unowned".into(),
            4 => {
                circuit.coupled_inductor_pairs[0].branch1_ordinal =
                    circuit.coupled_inductor_pairs[0].branch2_ordinal
            }
            5 => circuit.couplings[0].inductor_names[1] = "L1".into(),
            6 => circuit.couplings.clear(),
            _ => circuit.coupled_inductor_pairs.clear(),
        }
        let failure =
            PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options(), &NoAbort)
                .err()
                .unwrap();
        assert!(
            failure.to_string().contains("coupling"),
            "{mutation}: {failure}"
        );
    }
}

#[test]
fn prepared_event_circuit_refuses_unowned_equations_and_obeys_limits_and_abort() {
    let options = options();
    let unsupported = build(
        "unsupported event\nV1 a 0 1\nC1 a 0 1p\nH1 b 0 V1 1\nR1 b 0 1k\nD1 b 0 DM\n.model DM D\n.end\n",
    );
    let failure =
        PreparedEventCircuit::for_finite_voltages(&unsupported, 1e-20, &options, &NoAbort)
            .err()
            .unwrap();
    assert!(
        failure.to_string().contains("voltage-impulse descriptor"),
        "{failure}"
    );
    let mut circuit = build("event\nV1 a 0 1\nR1 a 0 1k\n.end\n");
    let mut restricted = self::options();
    restricted.limits.max_matrix_unknowns = 1;
    assert!(matches!(
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &restricted, &NoAbort),
        Err(SimulationError::ResourceLimit(_))
    ));
    let sampler =
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
    assert!(
        sampler
            .topology(0.0, SourceTimeSide::RightLimit, &restricted, &NoAbort)
            .is_err()
    );
    assert!(
        sampler
            .topology(0.0, SourceTimeSide::Published, &options, &NoAbort)
            .is_err()
    );
    struct Stop;
    impl AbortSignal for Stop {
        fn is_aborted(&self) -> bool {
            true
        }
    }
    assert!(matches!(
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &Stop),
        Err(SimulationError::Aborted)
    ));
    circuit.allocate_branch();
    let failure = PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort)
        .err()
        .unwrap();
    assert!(
        failure.to_string().contains("no physical event owner"),
        "{failure}"
    );
}

#[test]
fn prepared_event_circuit_preserves_numeric_trial_failure_for_backtracking() {
    let mut circuit = build("overflow probe\nR1 a 0 1\n.end\n");
    circuit.resistors.conductances[0] = 1e200;
    let options = options();
    let mut sampler =
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort).unwrap();
    let invalid = sampler
        .sample(
            0.0,
            SourceTimeSide::RightLimit,
            &[1e200],
            &[],
            &options,
            &NoAbort,
        )
        .unwrap();
    assert!(invalid.nonfinite(1).unwrap());
    let valid = sampler
        .sample(
            0.0,
            SourceTimeSide::RightLimit,
            &[1e-200],
            &[],
            &options,
            &NoAbort,
        )
        .unwrap();
    assert!(!valid.nonfinite(1).unwrap());
    close(valid.f.values[0], 1.0, 1e-15);
}

#[test]
fn prepared_event_circuit_checks_storage_budget_and_auxiliary_capacitor_ownership() {
    let mut circuit = build("capacitor event\nV1 a 0 1\nC1 a 0 1p\n.end\n");
    let mut options = options();
    options.limits.max_result_values = circuit.matrix_size() * 64;
    assert!(matches!(
        PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort),
        Err(SimulationError::ResourceLimit(_))
    ));
    options.limits = ResourceLimits::default();
    circuit.capacitors.ic_branch_indices[0] = Some(circuit.voltage_sources.branch_indices[0]);
    let failure = PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort)
        .err()
        .unwrap();
    assert!(failure.to_string().contains("multiple owners"), "{failure}");
    circuit.capacitors.ic_branch_indices[0] = None;
    circuit.capacitors.capacitances.clear();
    let failure = PreparedEventCircuit::for_finite_voltages(&circuit, 1e-20, &options, &NoAbort)
        .err()
        .unwrap();
    assert!(
        failure.to_string().contains("unaligned capacitor"),
        "{failure}"
    );
}

#[test]
fn capacitor_current_rows_keep_physical_charge_and_exclusive_ownership() {
    let deck = crate::Netlist::parse(
        "Capacitor rows\nVp p 0 2\nVn n 0 .5\nC1 p n 2 IC=.25\nC0 p n 0 IC=.25\n.end\n",
    )
    .unwrap();
    let engine = crate::Engine::new(
        crate::SimulationConfig::default().with_spice_dialect(crate::engine::SpiceDialect::Xyce),
    );
    let mut circuit = engine.build_circuit(&deck).unwrap();
    let options = options();
    let mut state = vec![0.0; circuit.matrix_size()];
    let p = circuit.capacitors.stamps[0].pp.row;
    let n = circuit.capacitors.stamps[0].nn.row;
    let c = circuit.num_nodes() + circuit.capacitors.ic_branch_indices[0].unwrap() - 1;
    let zero = circuit.num_nodes() + circuit.capacitors.ic_branch_indices[1].unwrap() - 1;
    state[p - 1] = 2.0;
    state[n - 1] = 0.5;
    state[c] = 0.75;
    let mut sampler = PreparedEventCircuit::new(&circuit, 1e-20, &options, &NoAbort).unwrap();
    assert!(sampler.linear_descriptor().is_some());
    assert!(
        sampler
            .topology(0.0, SourceTimeSide::RightLimit, &options, &NoAbort)
            .is_err()
    );
    let sample = sampler
        .sample(
            0.0,
            SourceTimeSide::RightLimit,
            &state,
            &[],
            &options,
            &NoAbort,
        )
        .unwrap();
    // The auxiliary capacitor owns Q=-C*(Vp-Vn), F=I_C. Its charge
    // must not be counted a second time in the terminal KCL rows.
    close(sample.f.values[p - 1], 0.75, 0.0);
    close(sample.f.values[n - 1], -0.75, 0.0);
    close(sample.f.values[c], 0.75, 0.0);
    close(sample.q.values[c], -3.0, 0.0);
    assert!(
        sample
            .q
            .values
            .iter()
            .enumerate()
            .all(|(i, &q)| i == c || q == 0.0)
    );
    assert_eq!(sample.f.rows[zero], vec![(zero, 1.0)]);
    drop(sampler);
    // A descriptor-only row still claims the branch, including when another
    // descriptor-only capacitor tries to use the same current coordinate.
    circuit.capacitors.ic_branch_indices[1] = circuit.capacitors.ic_branch_indices[0];
    let failure = PreparedEventCircuit::new(&circuit, 1e-20, &options, &NoAbort)
        .err()
        .unwrap();
    assert!(failure.to_string().contains("multiple owners"), "{failure}");
}

#[test]
fn source_event_classification_settles_regular_rlc_storage_by_topology() {
    // No budget for the exact descriptor: a regular network never needs one.
    let mut restricted = options();
    restricted.limits.max_matrix_unknowns = 1;
    let mut ladder = String::from("RLC ladder\nVs n0 0 SIN(0 10 60 0 0)\n");
    for section in 0..300 {
        let next = section + 1;
        ladder.push_str(&format!(
            "R{section} n{section} m{section} 10\nL{section} m{section} n{next} 1n\nC{section} n{next} 0 1p\n"
        ));
    }
    ladder.push_str("Rbig n300 0 1k\n.end\n");
    let ladder = build(&ladder);
    assert!(
        !PreparedEventCircuit::has_linear_events(&ladder, 1e-20, &restricted, &NoAbort).unwrap()
    );
    // A CV-loop or an LI-cutset constrains storage and keeps the exact
    // classification; on a regular ladder the descriptor agrees.
    for (deck, impulses) in [
        (
            "CV loop\nV1 a 0 1\nC1 a 0 1p\nR1 a b 1k\nC2 b 0 1p\n.end\n",
            true,
        ),
        (
            "LI cutset\nI1 0 a 1m\nL1 a 0 1n\nR1 a b 1k\nL2 b 0 1n\n.end\n",
            true,
        ),
        (
            "RLC sections\nV1 a 0 1\nR1 a b 10\nL1 b c 1n\nC1 c 0 1p\nR2 c d 10\nL2 d e 1n\nC2 e 0 1p\n.end\n",
            false,
        ),
        (
            "Coupled RL\nV1 a 0 1\nR1 a b 10\nL1 b 0 1n\nL2 c 0 4n\nR2 c 0 10\nK1 L1 L2 0.5\n.end\n",
            false,
        ),
    ] {
        let circuit = build(deck);
        assert_eq!(
            PreparedEventCircuit::has_linear_events(&circuit, 1e-20, &restricted, &NoAbort)
                .is_err(),
            impulses,
            "{deck}"
        );
        let descriptor = PreparedEventCircuit::new(&circuit, 1e-20, &options(), &NoAbort).unwrap();
        assert_eq!(
            descriptor
                .linear_descriptor()
                .is_some_and(|descriptor| descriptor.has_impulses()),
            impulses,
            "{deck}"
        );
    }
    // Perfect coupling leaves the inductance matrix singular, so only the
    // exact descriptor can classify it.
    let perfect = build(
        "Perfect coupling\nV1 a 0 1\nR1 a b 10\nL1 b 0 1n\nL2 c 0 4n\nR2 c 0 10\nK1 L1 L2 1\n.end\n",
    );
    assert!(
        PreparedEventCircuit::has_linear_events(&perfect, 1e-20, &restricted, &NoAbort).is_err()
    );
}

#[test]
fn an_inductor_only_cutset_carries_no_source_impulse() {
    // An inductor open at one end pins its current at zero: the cutset it
    // forms alone is index 2, yet no source event can force its flux, so
    // the topology settles it without the exact descriptor. A current
    // source on the same cutset forces the flux and keeps the descriptor.
    let mut restricted = options();
    restricted.limits.max_matrix_unknowns = 1;
    for (deck, forced) in [
        (
            "open inductor\nV1 a 0 1\nR1 a b 1k\nL1 b c 1n\nC1 b 0 1p\n.end\n",
            false,
        ),
        (
            "forced cutset\nV1 a 0 1\nR1 a b 1k\nL1 b c 1n\nC1 b 0 1p\nI1 0 c 1m\n.end\n",
            true,
        ),
    ] {
        let circuit = build(deck);
        assert_eq!(
            PreparedEventCircuit::has_linear_events(&circuit, 1e-20, &restricted, &NoAbort)
                .is_err(),
            forced,
            "{deck}"
        );
        // The exact descriptor agrees: from empty storage onto the sources,
        // its structural impulse orders carry action only when forced.
        let sampler = PreparedEventCircuit::new(&circuit, 1e-20, &options(), &NoAbort).unwrap();
        let descriptor = sampler.linear_descriptor().unwrap();
        assert!(descriptor.has_impulses(), "{deck}");
        let storage = descriptor
            .storage(&vec![0.0; circuit.matrix_size()], &options(), &NoAbort)
            .unwrap();
        let transition = descriptor
            .evaluate(&circuit, 0.0, &storage, &options(), &NoAbort)
            .unwrap();
        let action = (0..transition.impulse_count())
            .flat_map(|order| transition.impulse(order).unwrap().iter().copied())
            .any(|value| value != 0.0);
        assert_eq!(action, forced, "{deck}");
    }
}
