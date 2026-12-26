use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::{Netlist, ParseError, StartupDirectiveKind};

fn waveform_at_zero(result: &rspice_core::engine::TransientResult, node: &str) -> f64 {
    result
        .try_voltage_waveform_named(node)
        .unwrap_or_else(|| panic!("missing waveform for {node}"))[0]
}

#[test]
fn direct_startup_solves_many_common_modes_with_grounded_clamps() {
    let mut deck =
        String::from("* independent startup groups\nV1 in 0 1\nR0 c 0 1k\n.IC V(c)=0.125\n");
    for i in 1..=32 {
        deck.push_str(&format!(
            "Ra{i} in a{i} 1k\nRb{i} b{i} 0 1k\n.IC V(a{i},b{i})={}\n",
            f64::from(i) / 64.
        ));
    }
    deck.push_str(".end\n");
    let result = Engine::default()
        .run_tran(&Netlist::parse(&deck).unwrap(), 2e-9, 1e-9)
        .unwrap();
    assert_eq!(waveform_at_zero(&result, "c"), 0.125);
    for i in 1..=32 {
        let a = waveform_at_zero(&result, &format!("a{i}"));
        let b = waveform_at_zero(&result, &format!("b{i}"));
        assert!((a + b - 1.).abs() < 1e-12);
        assert!((a - b - f64::from(i) / 64.).abs() < 1e-12);
    }
}

fn dc_voltage(result: &rspice_core::solver::SimulationResult, node: &str) -> f64 {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("missing operating-point node {node}"));
    result.node_voltages[index]
}

#[test]
fn uic_capacitor_stack_keeps_its_charge_in_either_order_and_polarity() {
    for stack in [
        "C1 a b 1u IC=1\nC2 b 0 1u IC=2",
        "C2 b 0 1u IC=2\nC1 a b 1u IC=1",
        "C1 b a 1u IC=-1\nC2 0 b 1u IC=-2",
    ] {
        let netlist = Netlist::parse(&format!(
            "* series RC sections\n{stack}\nR1 a b 1k\nR2 b 0 1k\n.tran 1u 1m UIC\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let (first, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&netlist, 0.5e-3, 1e-6, &rspice_core::NoAbort)
            .unwrap();
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        let (rest, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, 1e-3, 1e-6, &rspice_core::NoAbort)
            .unwrap();
        assert_eq!(waveform_at_zero(&first, "a"), 3.0);
        assert_eq!(waveform_at_zero(&first, "b"), 2.0);
        assert_eq!(rest.time.last().copied(), Some(1e-3));
        for result in [&first, &rest] {
            for (&time, &out) in result
                .time
                .iter()
                .zip(result.try_voltage_waveform_named("a").unwrap())
            {
                let expected = 3.0 * (-time / 1e-3).exp();
                assert!(
                    (out - expected).abs() < 1e-4,
                    "{stack}, t={time}, V(a)={out}"
                );
            }
        }
    }
}

#[test]
fn uic_omitted_capacitor_starts_uncharged_regardless_of_stack_labels_and_order() {
    let engine = Engine::default();
    for (top, cards) in [
        ("a", "C1 a b 1u IC=1\nC2 b 0 1u"),
        ("z", "C1 z b 1u IC=1\nC2 b 0 1u"),
        ("a", "C2 0 b 1u\nC1 b a 1u IC=-1"),
        ("a", "C1 a b 1u IC=1\nC2 b 0 1u IC=0"),
        (
            "a",
            "X1 a b stack\n.subckt stack p n\nC1 p n 1u IC=1\n.ends\nC2 b 0 1u",
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "series RC sections\n{cards}\nR1 {top} b 1k\nR2 b 0 1k\n.tran 1u 1m UIC\n.end"
        ))
        .unwrap();
        let (first, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&deck, 0.5e-3, 1e-6, &rspice_core::NoAbort)
            .unwrap();
        let (last, _) = engine
            .run_tran_resume_with_abort(
                &deck,
                &checkpoint.into_checkpoint().unwrap(),
                1e-3,
                1e-6,
                &rspice_core::NoAbort,
            )
            .unwrap();
        for run in [&first, &last] {
            let upper = run.try_voltage_waveform_named(top).unwrap();
            let lower = run.try_voltage_waveform_named("b").unwrap();
            for (i, &t) in run.time.iter().enumerate() {
                assert!(lower[i].abs() < 1e-10, "{cards} at {t}: {}", lower[i]);
                assert!(
                    (upper[i] - (-t / 1e-3).exp()).abs() < 1e-5,
                    "{cards} at {t}"
                );
            }
        }
    }
}

#[test]
fn uic_uncharged_plates_connect_stacks_through_free_terminals() {
    for (extra, initial) in [
        ("C3 c d 1u\nC4 d 0 1u\nC5 a e 1u", [1., 0., 0., 0., 1.]),
        ("C4 d 0 1u\nC3 c d 1u IC=2", [3., 2., 2., 0., 0.]),
        ("C3 c d 1u IC=2", [0., -1., -1., -3., 0.]),
        ("C3 c d 1u\n.IC V(d)=2", [3., 2., 2., 2., 0.]),
    ] {
        let deck = Netlist::parse(&format!(
            "stack with free plates\nC1 a b 1u IC=1\nC2 b c 1u\n{extra}\n\
             R1 a 0 1k\nR2 b 0 1k\nR3 c 0 1k\nR4 d 0 1k\nR5 e 0 1k\n.tran 1u 2u UIC\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 2e-6, 1e-6).unwrap();
        for (node, expected) in ["a", "b", "c", "d", "e"].into_iter().zip(initial) {
            let v = waveform_at_zero(&result, node);
            assert!((v - expected).abs() < 1e-12, "{extra}: V({node})={v}");
        }
    }
}

#[test]
fn uic_keeps_free_plates_uncharged_above_a_grounded_initial_voltage() {
    for cards in [
        "C1 b 0 1u IC=1.5\nC2 a b 1u\nC3 z a 1u",
        "C3 a z 1u\nC2 b a 1u\nC1 0 b 1u IC=-1.5",
        "C3 z a 1u\nC1 b 0 1u IC=1.5\nC2 a b 1u IC=0",
    ] {
        // The lower section discharges with tau = 1 ms. Neither upper
        // section has initial charge or a path that can charge it.
        let deck = Netlist::parse(&format!(
            "grounded stack\n{cards}\nR1 b 0 1k\nR2 a b 1k\nR3 z a 1k\n.tran 1u 1m UIC\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 1e-3, 1e-6).unwrap();
        let lower = result.try_voltage_waveform_named("b").unwrap();
        assert_eq!(lower[0], 1.5);
        for node in ["a", "z"] {
            let upper = result.try_voltage_waveform_named(node).unwrap();
            for (i, &v) in upper.iter().enumerate() {
                assert!(
                    (v - lower[i]).abs() < 1e-10,
                    "{cards}: V({node})={v} at {}",
                    result.time[i]
                );
            }
        }
    }
}

#[test]
fn uic_balances_conflicting_zero_defaults_without_moving_authored_voltages() {
    for (extra, expected) in [("", -0.25), (".ic v(b)=2", 2.)] {
        // With no explicit anchor, 1u * V(a) + 3u * V(b) = 0.
        let deck = Netlist::parse(&format!(
            "floating plates\nC1 a b 1u IC=1\nC2 a 0 1u\nC3 b 0 3u\n\
             R1 a 0 1k\nR2 b 0 1k\n{extra}\n.tran 1u 2u UIC\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 2e-6, 1e-6).unwrap();
        assert!((waveform_at_zero(&result, "a") - expected - 1.).abs() < 1e-12);
        assert!((waveform_at_zero(&result, "b") - expected).abs() < 1e-12);
    }
}

#[test]
fn uic_floating_capacitor_stack_has_a_stable_reference_and_honors_an_anchor() {
    for stack in [
        "C1 a b 1u IC=1\nC2 b c 1u IC=2",
        "C2 b c 1u IC=2\nC1 a b 1u IC=1",
    ] {
        for (anchor, common) in [("", 0.0), (".IC V(c)=4", 7.0)] {
            let deck = format!(
                "* floating capacitor initial conditions\n{stack}\n{anchor}\n\
                 R1 a 0 1k\nR2 b 0 1k\nR3 c 0 1k\n.tran 1u 2u UIC\n.end"
            );
            let netlist = Netlist::parse(&deck).unwrap();
            let result = Engine::default().run_tran(&netlist, 2e-6, 1e-6).unwrap();
            for (node, expected) in [("a", common), ("b", common - 1.0), ("c", common - 3.0)] {
                assert_eq!(waveform_at_zero(&result, node), expected, "{deck}");
            }
        }
    }
}

#[test]
fn uic_rejects_inconsistent_capacitor_cycles_and_node_anchors() {
    for (last, labels) in [
        ("C3 a 0 1u IC=4", ["C1", "C2", "C3"]),
        (".IC V(a)=4", ["C1", "C2", ".IC"]),
    ] {
        let deck = format!(
            "* contradictory stack\nC1 a b 1u IC=1\nC2 b 0 1u IC=2\n{last}\n\
             R1 a b 1k\nR2 b 0 1k\n.tran 1u 2u UIC\n.end"
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let message = Engine::default()
            .run_tran(&netlist, 2e-6, 1e-6)
            .unwrap_err()
            .to_string()
            .to_ascii_uppercase();
        for label in labels {
            assert!(message.contains(label), "missing {label} in {message}");
        }
    }
}

#[test]
fn uic_applies_a_true_differential_initial_condition() {
    let netlist = Netlist::parse(
        "differential UIC\n\
         C1 a 0 1u\n\
         C2 b 0 1u\n\
         R1 a 0 1meg\n\
         R2 b 0 1meg\n\
         .IC V(a,b)=1.5\n\
         .TRAN 1u 2u UIC\n\
         .END\n",
    )
    .expect("differential UIC deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 2e-6, 1e-6)
        .expect("differential UIC transient solves");
    let a = waveform_at_zero(&result, "a");
    let b = waveform_at_zero(&result, "b");
    assert_eq!((a - b).to_bits(), 1.5f64.to_bits());
}

#[test]
fn ground_may_be_either_differential_terminal() {
    for (target, expected) in [("V(a,0)=2", 2.0_f64), ("V(0,a)=-2", 2.0_f64)] {
        let source = format!(
            "ground terminal differential IC\nC1 a 0 1u\nR1 a 0 1meg\n.IC {target}\n.TRAN 1u 1u UIC\n.END\n"
        );
        let netlist = Netlist::parse(&source).expect("ground-terminal IC parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 1e-6, 1e-6)
            .expect("ground-terminal UIC transient solves");
        assert_eq!(waveform_at_zero(&result, "a").to_bits(), expected.to_bits());
    }
}

/// The held difference is a 1 V source between a and b: 0.5 mA enters
/// through R1 and leaves through R3, so V(b) = 0.5 V and V(a) = 1.5 V, as
/// QSPICE and LTspice start it.
#[test]
fn ordinary_transient_holds_the_difference_during_its_t0_bias_solve() {
    let netlist = Netlist::parse(
        "differential constrained bias\n\
         V1 in 0 2\n\
         R1 in a 1k\n\
         R2 a b 1k\n\
         R3 b 0 1k\n\
         C1 b 0 1u\n\
         .IC V(a,b)=1\n\
         .TRAN 1u 2u\n\
         .END\n",
    )
    .expect("ordinary differential startup parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 2e-6, 1e-6)
        .expect("ordinary differential startup solves");
    let a = waveform_at_zero(&result, "a");
    let b = waveform_at_zero(&result, "b");
    assert!(
        (a - 1.5).abs() <= 5e-12,
        "unexpected constrained V(a)={a:e}"
    );
    assert!(
        (b - 0.5).abs() <= 5e-12,
        "unexpected constrained V(b)={b:e}"
    );
    assert_eq!((a - b).to_bits(), 1.0f64.to_bits());
}

/// A floating `.IC` between a and b holds the bias solve as a 0.25 V ideal
/// source there would: both resistors carry (1 - 0.25) / 2k = 0.375 mA, so
/// V(a) = 0.625 V and V(b) = 0.375 V in either polarity, in every dialect, as
/// QSPICE and LTspice start it. Once released, C1 charges through R1 + R2
/// toward 1 V with a 2 ms time constant.
#[test]
fn a_floating_difference_keeps_the_current_balance_of_both_nodes() {
    let circuit = "V1 in 0 1\nR1 in a 1k\nR2 b 0 1k\n";
    let held_by = |hold: &str, dialect: SpiceDialect| {
        let netlist = Netlist::parse(&format!(
            "floating differential bias\n{circuit}{hold}\n.TRAN 1u 20u 0 0.1u\n.END\n"
        ))
        .expect("floating differential bias parses");
        Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_tran(&netlist, 20e-6, 0.1e-6)
            .expect("floating differential bias solves")
    };
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let control = held_by("V2 a b 0.25", dialect);
        let control_a = waveform_at_zero(&control, "a");
        let control_b = waveform_at_zero(&control, "b");
        assert!((control_a - 0.625).abs() < 1e-12 && (control_b - 0.375).abs() < 1e-12);
        for card in [".IC V(a,b)=0.25", ".IC V(b,a)=-0.25"] {
            let result = held_by(&format!("C1 a b 1u\n{card}"), dialect);
            let case = format!("{dialect:?}, {card}");
            let a = waveform_at_zero(&result, "a");
            let b = waveform_at_zero(&result, "b");
            assert!((a - control_a).abs() < 1e-12, "{case}: V(a)={a}");
            assert!((b - control_b).abs() < 1e-12, "{case}: V(b)={b}");
            let r1 = result.try_branch_current_waveform_named("r1").unwrap()[0];
            let r2 = result.try_branch_current_waveform_named("r2").unwrap()[0];
            assert!(
                (r1 - 0.375e-3).abs() < 1e-15 && (r2 - 0.375e-3).abs() < 1e-15,
                "{case}: I(R1)={r1}, I(R2)={r2}"
            );
            let end = result.time.len() - 1;
            let difference = result.try_voltage_waveform_named("a").unwrap()[end]
                - result.try_voltage_waveform_named("b").unwrap()[end];
            let released = 1.0 - 0.75 * (-result.time[end] / 2e-3).exp();
            assert!(
                (difference - released).abs() < 1e-6,
                "{case}: V(a,b) at {} is {difference}, charging gives {released}",
                result.time[end]
            );
        }
    }
}

/// The operating point holds a floating `.IC` the same way where the dialect
/// holds `.IC` there at all; QSPICE and LTspice print 0.625 V and 0.375 V.
#[test]
fn a_held_operating_point_keeps_a_floating_difference_balanced() {
    let netlist = Netlist::parse(
        "floating differential operating point\n\
         V1 in 0 1\nR1 in a 1k\nR2 b 0 1k\nC1 a b 1u\n\
         .IC V(a,b)=0.25\n.OP\n.END\n",
    )
    .expect("floating differential operating point parses");
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Xyce] {
        let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&netlist)
            .expect("floating differential operating point solves");
        let (a, b) = (dc_voltage(&result, "a"), dc_voltage(&result, "b"));
        assert!(
            (a - 0.625).abs() < 1e-12 && (b - 0.375).abs() < 1e-12,
            "{dialect:?}: V(a)={a}, V(b)={b}"
        );
    }
}

#[test]
fn consistent_dependent_constraints_are_reduced_without_a_singular_row() {
    let netlist = Netlist::parse(
        "dependent differential constraints\n\
         C1 a 0 1u\n\
         C2 b 0 1u\n\
         R1 a 0 1meg\n\
         R2 b 0 1meg\n\
         .IC V(a,b)=1 V(b,0)=2 V(a,0)=3\n\
         .TRAN 1u 1u UIC\n\
         .END\n",
    )
    .expect("consistent dependent startup graph parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1e-6, 1e-6)
        .expect("rank-reduced UIC transient solves");
    assert_eq!(waveform_at_zero(&result, "a").to_bits(), 3.0f64.to_bits());
    assert_eq!(waveform_at_zero(&result, "b").to_bits(), 2.0f64.to_bits());
}

#[test]
fn scoped_differential_ic_targets_concrete_instance_nodes() {
    let netlist = Netlist::parse(
        "hierarchical differential UIC\n\
         X1 a b CELL PARAMS: DV=0.75\n\
         C1 a 0 1u\n\
         C2 b 0 1u\n\
         .SUBCKT CELL p n PARAMS: DV=1\n\
         .IC V(p,n)={DV}\n\
         R1 p n 1k\n\
         .ENDS\n\
         .TRAN 1u 1u UIC\n\
         .END\n",
    )
    .expect("hierarchical differential IC parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1e-6, 1e-6)
        .expect("hierarchical differential UIC transient solves");
    let difference = waveform_at_zero(&result, "a") - waveform_at_zero(&result, "b");
    assert_eq!(difference.to_bits(), 0.75f64.to_bits());
}

#[test]
fn differential_nodeset_is_a_released_guess_not_a_final_dc_constraint() {
    let netlist = Netlist::parse(
        "differential NODESET release\n\
         V1 in 0 1\n\
         R1 in a 1k\n\
         D1 a b DTEST\n\
         R2 b 0 1k\n\
         .MODEL DTEST D(IS=1e-12 N=1)\n\
         .NODESET V(a,b)=0.1\n\
         .OP\n\
         .END\n",
    )
    .expect("differential NODESET parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("differential NODESET operating point converges");
    let difference = dc_voltage(&result, "a") - dc_voltage(&result, "b");
    assert!(
        (difference - 0.1).abs() > 0.05,
        "NODESET remained installed in the final DC equations: {difference:e}"
    );
}

#[test]
fn consistent_duplicate_and_reversed_constraints_are_equivalent() {
    let baseline = Netlist::parse(
        "baseline differential UIC\n\
         C1 a 0 1u\n\
         C2 b 0 1u\n\
         .IC V(a,b)=1.25\n\
         .TRAN 1u 1u UIC\n\
         .END\n",
    )
    .expect("baseline constraint parses");
    let duplicate = Netlist::parse(
        "duplicate differential UIC\n\
         C1 a 0 1u\n\
         C2 b 0 1u\n\
         .IC V(a,b)=1.25 V(a,b)=1.25 V(b,a)=-1.25\n\
         .TRAN 1u 1u UIC\n\
         .END\n",
    )
    .expect("consistent duplicate constraints parse");
    let engine = Engine::new(SimulationConfig::default());
    let baseline = engine
        .run_tran(&baseline, 1e-6, 1e-6)
        .expect("baseline UIC transient solves");
    let duplicate = engine
        .run_tran(&duplicate, 1e-6, 1e-6)
        .expect("duplicate UIC transient solves");
    for node in ["a", "b"] {
        assert_eq!(
            waveform_at_zero(&duplicate, node).to_bits(),
            waveform_at_zero(&baseline, node).to_bits(),
            "duplicate constraint changed {node}"
        );
    }
}

#[test]
fn a_redefined_node_starts_at_the_last_card_that_named_it() {
    // Xyce 7.10 keeps `.IC` in a per-node map (`op_data[lid] = value`) and
    // ngspice 46 does the same (`node->ic = value`), so the last card owns
    // the node. Dropping the earlier card at parse time is what makes the
    // executed value match: the engine's constraint reduction keeps the
    // first edge it walks, so retaining both would elect 0.25.
    let netlist = Netlist::parse(
        "redefined initial condition\n\
         C1 a 0 1u\n\
         R1 a 0 1meg\n\
         .IC V(a)=0.25\n\
         .IC V(a)=0.75\n\
         .TRAN 1u 1u UIC\n\
         .END\n",
    )
    .expect("a redefined startup node is not a conflict");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1e-6, 1e-6)
        .expect("redefined UIC transient solves");
    assert_eq!(waveform_at_zero(&result, "a").to_bits(), 0.75f64.to_bits());
}

#[test]
fn a_redefined_subcircuit_node_takes_the_last_card_at_every_instance() {
    let netlist = Netlist::parse(
        "scoped redefined initial condition\n\
         X1 0 CELL params: vmid=0.75\n\
         X2 0 CELL params: vmid=0.25\n\
         .SUBCKT CELL b params: vmid=5.0\n\
         C1 mid b 1u\n\
         R1 mid b 1meg\n\
         .IC V(mid)=0.0\n\
         .IC V(mid)={vmid}\n\
         .ENDS\n\
         .TRAN 1u 1u UIC\n\
         .END\n",
    )
    .expect("a redefined scoped startup node is not a conflict");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1e-6, 1e-6)
        .expect("redefined scoped UIC transient solves");
    assert_eq!(
        waveform_at_zero(&result, "X1.MID").to_bits(),
        0.75f64.to_bits()
    );
    assert_eq!(
        waveform_at_zero(&result, "X2.MID").to_bits(),
        0.25f64.to_bits()
    );
}

#[test]
fn inconsistent_duplicate_constraint_reports_both_source_lines() {
    let error = Netlist::parse(
        "duplicate conflict\n\
         R1 a 0 1k\n\
         R2 b 0 1k\n\
         .IC V(a,b)=1\n\
         .IC V(b,a)=-2\n\
         .END\n",
    )
    .expect_err("inconsistent duplicate constraint must fail");
    let ParseError::StartupConstraintConflict(conflict) = error else {
        panic!("expected typed startup conflict, got {error}");
    };
    assert_eq!(conflict.kind, StartupDirectiveKind::Ic);
    assert_eq!(conflict.established.line, 4);
    assert_eq!(conflict.conflicting.line, 5);
    assert_eq!(conflict.positive, "B");
    assert_eq!(conflict.negative, "A");
    assert_eq!(conflict.expected.to_bits(), (-1.0f64).to_bits());
    assert_eq!(conflict.actual.to_bits(), (-2.0f64).to_bits());
}

#[test]
fn malformed_or_nonfinite_voltage_targets_fail_at_the_authored_line() {
    for (directive, expected) in [
        (".IC V(a,b) 1", "requires '=value'"),
        (".NODESET V(a,b) 1", "requires '=value'"),
        (".IC V(a,b)=1e309", "must be finite"),
        (".NODESET V(a,b)=-1e309", "must be finite"),
        (".IC V(a,b,c)=1", "Expected ')'"),
        (".NODESET V(a,)=1", "Expected node"),
    ] {
        let source =
            format!("malformed differential startup\nR1 a 0 1k\nR2 b 0 1k\n{directive}\n.END\n");
        let error = Netlist::parse(&source)
            .expect_err("malformed differential startup syntax must fail")
            .to_string();
        assert!(
            error.contains("line 4") && error.contains(expected),
            "{directive} returned the wrong diagnostic: {error}"
        );
    }
}

#[test]
fn scoped_differential_nodeset_matches_the_flat_constraint_and_is_released() {
    let flat = Netlist::parse(
        "flat differential nodeset\n\
         V1 in 0 1\n\
         R1 in a 1k\n\
         D1 a b DTEST\n\
         R2 b 0 1k\n\
         .MODEL DTEST D(IS=1e-12 N=1)\n\
         .NODESET V(a,b)=0.1\n\
         .OP\n\
         .END\n",
    )
    .expect("flat nodeset parses");
    let scoped = Netlist::parse(
        "scoped differential nodeset\n\
         V1 in 0 1\n\
         X1 in 0 CELL PARAMS: GUESS=0.1\n\
         .SUBCKT CELL p n PARAMS: GUESS=0\n\
         R1 p a 1k\n\
         D1 a b DTEST\n\
         R2 b n 1k\n\
         .MODEL DTEST D(IS=1e-12 N=1)\n\
         .NODESET V(a,b)={GUESS}\n\
         .ENDS\n\
         .OP\n\
         .END\n",
    )
    .expect("scoped nodeset parses");
    let engine = Engine::new(SimulationConfig::default());
    let flat = engine.run_dc_op(&flat).expect("flat nodeset OP solves");
    let scoped = engine.run_dc_op(&scoped).expect("scoped nodeset OP solves");
    let flat_difference = dc_voltage(&flat, "a") - dc_voltage(&flat, "b");
    let scoped_difference = dc_voltage(&scoped, "X1.A") - dc_voltage(&scoped, "X1.B");
    assert!(
        (flat_difference - scoped_difference).abs() <= 1e-12,
        "flat={flat_difference:e}, scoped={scoped_difference:e}"
    );
    assert!(
        (scoped_difference - 0.1).abs() > 0.05,
        "scoped NODESET remained installed: {scoped_difference:e}"
    );
}
