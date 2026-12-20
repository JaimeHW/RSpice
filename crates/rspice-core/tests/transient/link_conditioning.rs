use rspice_core::{Engine, Netlist};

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
