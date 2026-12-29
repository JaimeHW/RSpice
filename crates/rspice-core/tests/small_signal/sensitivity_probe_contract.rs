//! Physical probe identities and signed/zero differential sensitivity outputs.
use rspice_core::analysis::{AcSensitivityOutput, SensitivityUnavailability};
use rspice_core::engine::SensitivityCardResult;
use rspice_core::execution::{
    AnalysisInstanceId, AnalysisKind, AnalysisResultDocument, SignalUnit,
};
use rspice_core::{ComplexValue, Engine, Netlist, NoAbort};

const CIRCUIT: &str =
    "Sensitivity probes\n.param p=1k\nV1 in 0 DC 1 AC 1\nR1 in out {p}\nR2 out 0 1k\nC1 out 0 1n\n";

fn close(actual: ComplexValue, expected: ComplexValue) {
    assert!(
        (actual - expected).norm() <= 2e-8 * expected.norm().max(1e-12),
        "{actual} != {expected}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn authored_voltage_sensitivity_retains_physical_names_in_both_domains() {
    for (body, probe) in [
        (CIRCUIT.to_owned(), "V(out)"),
        ("Numeric nodes\nV1 20 10 DC 1 AC 1\nR0 10 0 1k\nR1 20 30 1k\nR2 30 10 1k\n".into(), "V(30,10)"),
        ("Hierarchy\nV1 in 0 DC 1 AC 1\nX1 in cell\n.subckt cell in\nR1 in out 1k\nR2 out 0 1k\n.ends\n".into(), "V(X1.out)"),
    ] {
        for sweep in ["", " AC LIN 2 1000 2000"] {
            let netlist = Netlist::parse(&format!("{body}.sens {probe} *R1 {sweep}\n.end\n")).unwrap();
            let result = Engine::default().run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort).unwrap();
            let actual = match result { SensitivityCardResult::Dc(result) => result.output, SensitivityCardResult::Ac(result) => result.output };
            assert!(actual.eq_ignore_ascii_case(probe), "{actual} != {probe}");
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sensitivity_card_resolves_both_nodes_with_the_deck_dialect() {
    // Native elaboration adds a lead meter to R1. Xyce omits it, so
    // native V(out,mid) indices would select V(guard,out) in this solve.
    let body = "Deck dialect\n.options rspice_dialect=xyce\nV1 in 0 1 AC 1\n\
        R1 in mid 1k Rpar=1k\nR2 mid out 1k\nR3 out 0 1k\nV2 guard 0 2 AC 3\n";
    for sweep in ["", " AC LIN 1 1k 1k"] {
        let netlist =
            Netlist::parse(&format!("{body}.sens V(out,mid) R3:R{sweep}\n.end\n")).unwrap();
        let result = Engine::default()
            .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
            .unwrap();
        let (name, value, slope) = match &result {
            SensitivityCardResult::Dc(r) => (
                &r.output,
                r.output_value.into(),
                r.get("R3").unwrap().absolute.into(),
            ),
            SensitivityCardResult::Ac(r) => (
                &r.output,
                r.output_values[0],
                r.get("R3").unwrap().absolute[0],
            ),
        };
        assert!(name.eq_ignore_ascii_case("V(out,mid)"), "{name}");
        // V(out,mid) = -R2/(500 + R2 + R3).
        close(value, (-0.4).into());
        close(slope, (1.6e-4).into());
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn shared_parameter_preserves_controlled_drops_and_the_remaining_drive() {
    let engine = Engine::default();
    let deck = Netlist::parse(
        "Mixed owners\n.param p=1\nV1 d s .1 AC .1\nV2 s e -.2 AC .2 -90\n\
         R1 s d {p}\nR3 e s {p}\nC1 d s {p*1n}\nR2 s 0 1e9\nI2 0 s 1e-9 AC 1e-9\n\
         H1 x s V1 1e-9\nH2 y x V2 2e-9\nV3 out y {p*5e-10} AC {p*5e-10} 180\n.end\n",
    )
    .unwrap();
    let node = engine
        .build_circuit(&deck)
        .unwrap()
        .get_node_by_name("out")
        .unwrap();
    // V(out) = V(s) + 1e-9 I(V1) + 2e-9 I(V2) + V3. The reversed V2
    // has dI/dp = -0.2 in DC and -0.2j in AC. V3 adds its own drive.
    let capacitive = std::f64::consts::TAU * 1e-7;
    let filters = ["PARAM:p".into()];
    for (output, dc, ac) in [
        (
            AcSensitivityOutput::Voltage {
                positive: node,
                negative: None,
            },
            2e-10,
            ComplexValue::new(-4e-10, -1e-9 * (0.4 + capacitive)),
        ),
        (
            AcSensitivityOutput::BranchCurrent("V1".into()),
            0.1,
            ComplexValue::new(0.1, -capacitive),
        ),
    ] {
        let bias = engine
            .run_sensitivity_dc_complete_with_abort(&deck, output.clone(), &filters, &NoAbort)
            .unwrap();
        let sweep = engine
            .run_sensitivity_ac_complete(&deck, output, &[1e3], &filters)
            .unwrap();
        close(bias.get("PARAM:P").unwrap().absolute.into(), dc.into());
        close(sweep.get("PARAM:P").unwrap().absolute[0], ac);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn complete_sensitivity_preserves_small_controlled_voltage_slopes() {
    let engine = Engine::default();
    let netlist = Netlist::parse(
        "Floating RC\nV1 d s .1 AC .1 90\nR1 s d 1\nC1 d s 1n\nR2 s 0 1e9\n\
         I2 0 s 1e-9 AC 1e-9\nH1 out s V1 -1e-9\n.end\n",
    )
    .unwrap();
    let node = engine
        .build_circuit(&netlist)
        .unwrap()
        .get_node_by_name("out")
        .unwrap();
    let voltage = |negative| AcSensitivityOutput::Voltage {
        positive: node,
        negative,
    };
    for (output, gain) in [
        (voltage(None), -1e-9),
        (voltage(Some(node)), 0.),
        (AcSensitivityOutput::BranchCurrent("V1".into()), 1.),
    ] {
        // H1 observes I(V1) = -V1 (1/R + jwC). Its output also carries
        // the much larger source voltage, independent of R and C.
        let dc = engine
            .run_sensitivity_dc_complete_with_abort(
                &netlist,
                output.clone(),
                &["R1".into()],
                &NoAbort,
            )
            .unwrap();
        let ac = engine
            .run_sensitivity_ac_complete(&netlist, output, &[1e3], &["R1".into(), "C1".into()])
            .unwrap();
        close(dc.get("R1").unwrap().absolute.into(), (0.1 * gain).into());
        close(
            ac.get("R1").unwrap().absolute[0],
            ComplexValue::new(0., 0.1 * gain),
        );
        close(
            ac.get("C1").unwrap().absolute[0],
            (100. * std::f64::consts::TAU * gain).into(),
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn linearized_sensitivity_reads_cancelled_bias_and_adjoint_drops_from_branches() {
    let engine = Engine::default();
    let netlist = Netlist::parse(
        "Floating resistor\nV1 d s -.1\nVG s 0 1e18\nR1 s d 1k\nF1 0 out V1 1\nR2 out 0 1\n.end\n",
    )
    .unwrap();
    let circuit = engine.build_circuit(&netlist).unwrap();
    let node = |name| circuit.get_node_by_name(name).unwrap();
    for (a, b, v) in [("d", "s", -0.1), ("s", "d", 0.1), ("d", "d", 0.)] {
        let pair = engine
            .run_sensitivity_linearized(&netlist, node(a), Some(node(b)))
            .unwrap();
        close(pair.output_value.into(), v.into());
    }
    let slope = engine
        .run_sensitivity_linearized(&netlist, node("out"), None)
        .unwrap();
    close(slope.get("R1").unwrap().absolute.into(), (-1e-7).into());

    // H1 observes V1's current. Its gain is too small to survive in
    // the difference of the two 1 Gohm adjoint values.
    let netlist = Netlist::parse(
        "Adjoint\nV1 d s .1\nI1 s d 0\nR1 d s 1k\nR2 s 0 1e9\nI2 0 s 1e-9\nH1 out s V1 1e-9\n.end\n"
    ).unwrap();
    let out = engine
        .build_circuit(&netlist)
        .unwrap()
        .get_node_by_name("out")
        .unwrap();
    let slope = engine
        .run_sensitivity_linearized(&netlist, out, None)
        .unwrap();
    close(slope.get("I1").unwrap().absolute.into(), 1e-9.into());
    close(slope.get("R1").unwrap().absolute.into(), 1e-16.into());
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn dc_fet_sensitivity_includes_the_operating_point_shunts_omitted_from_ac() {
    let engine = Engine::default();
    let forward = "VD d 0 3\nJ1 d out 0 fm\n.model fm NJF(VTO=-2 IS=1e-30)";
    let reverse = "VD d 0 -3\nJ1 0 out d fm\n.model fm PJF(VTO=-2 IS=1e-30)";
    let gate = "VD d 0 0\nM1 d out 0 fm\n.model fm VDMOS(VTO=3 IS=0 RG=1meg)";
    let drain = "M1 out 0 0 fm\n.model fm VDMOS(VTO=3 IS=0)";
    let body = "M1 out 0 0 fm\n.model fm VDMOS(VTO=3 IS=0 CJO=1f)";
    for (device, drive, r, gmin, gain) in [
        // A level-1 gate sees GMIN/10 to the acting source.
        (forward, -1., 1e6, 1e-5, 0.5),
        (reverse, 1., 1e6, 1e-5, 0.5),
        // Each VDMOS gate shunt lies behind RG. A built body diode
        // adds another GMIN to the 2.02 GMIN seen at an off drain.
        (gate, 1., 25e6, 1e-6, 26. / 51.),
        (drain, 1., 1e6, 1e-6, 1. / 3.02),
        (body, 1., 1e6, 1e-6, 1. / 4.02),
    ] {
        let netlist = Netlist::parse(&format!(
            "DC shunt slopes\nV1 in 0 {drive} AC 1\nR1 in out {r}\n{device}\n.options gmin={gmin}\n.end\n"
        )).unwrap();
        let node = engine
            .build_circuit(&netlist)
            .unwrap()
            .get_node_by_name("out")
            .unwrap();
        let output = AcSensitivityOutput::Voltage {
            positive: node,
            negative: None,
        };
        let complete = engine
            .run_sensitivity_dc_complete_with_abort(
                &netlist,
                output,
                &["V1".into(), "R1".into()],
                &NoAbort,
            )
            .unwrap();
        let adjoint = engine
            .run_sensitivity_linearized(&netlist, node, None)
            .unwrap();
        for result in [complete, adjoint] {
            close(result.get("V1").unwrap().absolute.into(), gain.into());
            close(
                result.get("R1").unwrap().absolute.into(),
                (-drive * gain * (1. - gain) / r).into(),
            );
        }
        let ac = engine.run_ac(&netlist, &[1.]).unwrap();
        close(ac[0].voltages[node - 1], 1.0.into());
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn classic_mos_dc_sensitivity_tracks_gate_and_bulk_bias() {
    let engine = Engine::default();
    for (device, gate, drain, bulk, ac_gm) in [
        (
            "M1 d g s b fet W=40u L=1u\n.model fet NMOS(level=2 VTO=.7 U0=450 NSUB=1e16 TOX=20n",
            2.,
            0.2,
            -0.4,
            Some(1.210489277963e-3),
        ),
        (
            "M1 d g s b fet W=40u L=1u\n.model fet NMOS(level=2 VTO=.7 U0=450 NSUB=1e16 TOX=20n NFS=3e11 XJ=.15u DELTA=.12",
            0.7,
            0.01,
            -0.15,
            None,
        ),
        (
            "M1 d g s b fet W=40u L=1u\n.model fet NMOS(level=3 VTO=.7",
            2.,
            2.,
            -0.25,
            Some(4.213432595565e-3),
        ),
        (
            "M1 s g d b fet W=40u L=1u\n.model fet PMOS(level=9 VTO=-.7 U0=450 THETA=.2 NSUB=1e16 TOX=20n RD=2 RS=3",
            -2.,
            -2.,
            0.25,
            None,
        ),
    ] {
        let deck = |gate: f64, bulk: f64| {
            Netlist::parse(&format!(
                "MOS slopes\n.param vp={gate:.16e}\nVD d 0 {drain}\nVG g 0 {{vp}} AC 1\n\
                 VS s 0 0\nH1 view 0 VS 1\nVB b 0 {bulk:.16e}\n{device} KP=200u GAMMA=.45 PHI=.61 VMAX=1e5)\n\
                 .sens I(VS) VG:DC VB:DC PARAM:vp\n.end\n"
            ))
            .unwrap()
        };
        let netlist = deck(gate, bulk);
        let SensitivityCardResult::Dc(dc) = engine
            .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
            .unwrap()
        else {
            unreachable!()
        };
        let current = |vg, vb| {
            engine
                .run_dc_op(&deck(vg, vb))
                .unwrap()
                .branch_current_named("VS")
                .unwrap()
        };
        let h = 5e-6;
        let slope = (current(gate + h, bulk) - current(gate - h, bulk)) / (2. * h);
        let body = (current(gate, bulk + h) - current(gate, bulk - h)) / (2. * h);
        close(dc.get("VB").unwrap().absolute.into(), body.into());
        for name in ["VG", "PARAM:VP"] {
            close(dc.get(name).unwrap().absolute.into(), slope.into());
        }
        // The one-ohm current-controlled source exposes the same slope
        // to the voltage-only DC adjoint.
        let node = engine
            .build_circuit(&netlist)
            .unwrap()
            .get_node_by_name("view")
            .unwrap();
        let adjoint = engine
            .run_sensitivity_linearized(&netlist, node, None)
            .unwrap();
        close(adjoint.get("VG").unwrap().absolute.into(), slope.into());
        if let Some(expected) = ac_gm {
            // LTspice and QSPICE use the classic model's approximate
            // transconductance in AC across both linear and saturated operation.
            let ac = engine.run_ac(&netlist, &[1.]).unwrap();
            let vs = ac[0].branch_names.iter().position(|n| n == "VS").unwrap();
            close(ac[0].currents[vs].re.into(), expected.into());
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sensitivity_of_an_ideal_resistor_branch_uses_its_current_and_signed_scale() {
    let engine = Engine::default();
    let y = ComplexValue::new(1e-6, std::f64::consts::TAU * 1e-6);
    for (card, field, scale) in [
        ("0", "R1", 1.),
        ("1k AC=0", "R1_AC", 1.),
        ("1k AC=0 M=-2 SCALE=3", "R1_AC", -1.5),
    ] {
        let deck = Netlist::parse(&format!(
            "Short\nV1 a 0 1 AC 1 90\nR1 a out {card}\nR2 out 0 1meg\nC1 out 0 1n\n.end"
        ))
        .unwrap();
        let positive = engine
            .build_circuit(&deck)
            .unwrap()
            .get_node_by_name("out")
            .unwrap();
        // Vout = j / (1 + R_eff Y). I(R1) = -I(V1) = Y Vout.
        let dv = ComplexValue::new(0., -scale) * y;
        for (output, expected) in [
            (
                AcSensitivityOutput::Voltage {
                    positive,
                    negative: None,
                },
                dv,
            ),
            (AcSensitivityOutput::BranchCurrent("R1".into()), y * dv),
            (AcSensitivityOutput::BranchCurrent("V1".into()), -y * dv),
        ] {
            let result = engine
                .run_sensitivity_ac_complete(&deck, output, &[1e3], &[field.into()])
                .unwrap();
            close(result.get(field).unwrap().absolute[0], expected);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn resistor_sensitivity_uses_the_active_ac_field() {
    let engine = Engine::default();
    for (options, card, field, expected) in [
        ("", "1k AC=0", "R1", 0.),
        (".options rspice_dialect=ltspice", "1k AC=0", "R1", -2.5e-4),
        (".options rspice_dialect=qspice", "1k AC=0", "R1", -2.5e-4),
        ("", "1k M=2 SCALE=3 AC=2k", "R1", 0.),
        ("", "1k M=2 SCALE=3 AC=2k", "R1_AC", -9.375e-5),
        ("", "1k M=2 SCALE=3 AC=2k", "R1_M", 0.09375),
        ("", "1k M=2 SCALE=3 AC=2k", "R1_SCALE", -0.0625),
    ] {
        let deck = Netlist::parse(&format!(
            "Divider\n{options}\nV1 a 0 1 AC 1\nR1 a out {card}\nR2 out 0 1k\n.end"
        ))
        .unwrap();
        let filter = if field == "R1" { "R1:R" } else { field };
        let result = engine
            .run_sensitivity_ac_complete(
                &deck,
                AcSensitivityOutput::BranchCurrent("V1".into()),
                &[1e3],
                &[filter.into()],
            )
            .unwrap();
        close(
            result.get(field).unwrap().absolute[0],
            (-expected / 1000.).into(),
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn resistor_sensitivity_counts_copies_of_the_whole_device() {
    let engine = Engine::default();
    // Vout = Rload / (Rload + (Rser + R1 || Rpar) / M).
    let child = "X1 a out cell M=2\n.subckt cell a b\nR1 a b 1k M=3 Rser=500 Rpar=2k\n.ends";
    // At 1 kHz the tiny link is effectively resistive. The unrelated
    // Lser and inherited Cpar must not force a noisy output difference.
    let weak = "C2 a 0 1u Lser=1m\nX1 a out cell M=2\n.subckt cell a b\nR1 a b 1m M=3 Rser=0.5m Cpar=1p\n.ends";
    for (device, load, field, expected) in [
        ("R1 a out 1k Rser=500 M=3", "500", "R1_M", 1. / 12.),
        ("R1 a out 1k Rser=500 M=3", "500", "RR1#SER", -1. / 6000.),
        ("R1 a out 1k Rser=500 M=-3", "1k", "R1_M", 2. / 3.),
        ("R1 a out 1m Rser=0.5m M=3", "1e12", "R1_M", 1. / 6e15),
        (child, "500", "X1.R1_M", 0.0336),
        (child, "500", "X1.RR1#SER", -1.728e-4),
        (child, "500", "X1.RR1#PAR", -1.92e-5),
        (child, "500", "X1.RR1#SER_M", 0.),
        (weak, "1e12", "X1.R1_M", 1. / 2.4e16),
    ] {
        let deck = Netlist::parse(&format!(
            "Copies\nV1 a 0 1 AC 1\n{device}\nR2 out 0 {load}\n.end"
        ))
        .unwrap();
        let output = AcSensitivityOutput::Voltage {
            positive: engine
                .build_circuit(&deck)
                .unwrap()
                .get_node_by_name("out")
                .unwrap(),
            negative: None,
        };
        let fields = [field.into()];
        let dc = engine
            .run_sensitivity_dc_complete_with_abort(&deck, output.clone(), &fields, &NoAbort)
            .unwrap();
        let ac = engine
            .run_sensitivity_ac_complete(&deck, output, &[1e3], &fields)
            .unwrap();
        close(dc.get(field).unwrap().absolute.into(), expected.into());
        close(ac.get(field).unwrap().absolute[0], expected.into());
    }
}

/// A BJT model row is the slope of the operating point at the bias it solved
/// to. The circuit rebuilt to difference the equations still owed its first
/// Newton load, so `IS` read the junction at its critical voltage: a collector
/// current of `Vt/sqrt(2)` whatever the bias, 322 times too large here.
///
/// The second bias sits past the critical voltage by more than the limiter's
/// `2 Vt`, where a limited probe would still be wrong.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_bjt_model_row_is_the_slope_of_the_operating_point() {
    for (saturation, base, load) in [(1e-16, 0.7, 1000.0), (1e-14, 0.9, 0.1)] {
        let deck = |is: f64, card: &str| {
            format!(
                "BJT\nVCC vcc 0 5\nVB b 0 {base}\nRC vcc c {load}\nQ1 c b 0 qn\n\
                 .model qn npn(is={is:e} bf=100)\n{card}\n.end\n"
            )
        };
        let netlist = Netlist::parse(&deck(saturation, ".sens v(c)")).unwrap();
        let SensitivityCardResult::Dc(result) = Engine::default()
            .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
            .unwrap()
        else {
            panic!("a DC sensitivity card answers with a DC result");
        };
        let actual = result.get("QN:IS").unwrap().absolute;
        let collector = |is: f64| {
            let netlist = Netlist::parse(&deck(is, ".op")).unwrap();
            let solved = Engine::default().run_dc_op(&netlist).unwrap();
            solved.try_voltage_named("c").unwrap()
        };
        let step = 1e-3 * saturation;
        let expected = (collector(saturation + step) - collector(saturation - step)) / (2.0 * step);
        assert!(
            ((actual - expected) / expected).abs() < 1e-4,
            "IS={saturation:e} VB={base}: {actual:e} != {expected:e}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn diode_model_sensitivity_keeps_the_bias_across_a_floating_source_stack() {
    let slope = |bias| {
        let deck = Netlist::parse(&format!(
            "Floating diode\nV1 c d 0.2\nV2 r 0 {bias}\nV3 d r -0.1\nD1 c d DM\n\
             .model DM D(IS=1n)\n.sens I(V1) DM:IS\n.end\n"
        ))
        .unwrap();
        let SensitivityCardResult::Dc(result) = Engine::default()
            .run_sensitivity_from_card_with_abort(&deck, &deck.analyses[0], &NoAbort)
            .unwrap()
        else {
            unreachable!()
        };
        result.get("DM:IS").unwrap().absolute
    };
    let reference = slope(0.);
    assert!(reference < 0. && (slope(1e18) / reference - 1.).abs() < 1e-8);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn grounded_positive_sensitivity_has_the_signed_rc_derivative() {
    let omega = std::f64::consts::TAU * 1000.0;
    let denominator = ComplexValue::new(2000.0, omega * 1e-3);
    let derivative = -1000.0 * ComplexValue::new(1.0, omega * 1e-6) / denominator.powi(2);
    for filter in ["R1", "PARAM:p"] {
        for sweep in ["", " AC LIN 1 1000 1000"] {
            let netlist =
                Netlist::parse(&format!("{CIRCUIT}.sens V(0,out) {filter}{sweep}\n.end\n"))
                    .unwrap();
            match Engine::default()
                .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
                .unwrap()
            {
                SensitivityCardResult::Dc(result) => {
                    assert!(result.output.eq_ignore_ascii_case("V(0,out)"));
                    close(result.output_value.into(), (-0.5).into());
                    close(result.sensitivities[0].absolute.into(), 0.00025.into());
                    close(
                        result.sensitivities[0].normalized.value().unwrap().into(),
                        (-0.5).into(),
                    );
                }
                SensitivityCardResult::Ac(result) => {
                    assert!(result.output.eq_ignore_ascii_case("V(0,out)"));
                    close(result.output_values[0], -1000.0 / denominator);
                    close(result.sensitivities[0].absolute[0], -derivative);
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn zero_probes_retain_zero_derivatives_and_undefined_normalization() {
    for probe in ["V(0)", "V(out,out)"] {
        for filter in ["R1", "PARAM:p"] {
            for sweep in ["", " AC LIN 1 1000 1000"] {
                let netlist =
                    Netlist::parse(&format!("{CIRCUIT}.sens {probe} {filter}{sweep}\n.end\n"))
                        .unwrap();
                match Engine::default()
                    .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
                    .unwrap()
                {
                    SensitivityCardResult::Dc(result) => {
                        assert_eq!(result.output_value, 0.0);
                        assert_eq!(result.sensitivities[0].absolute, 0.0);
                        assert_eq!(
                            result.sensitivities[0].normalized.reason(),
                            Some(SensitivityUnavailability::ZeroOutput)
                        );
                    }
                    SensitivityCardResult::Ac(result) => {
                        assert_eq!(result.output_values[0], ComplexValue::ZERO);
                        let trace = &result.sensitivities[0];
                        assert_eq!(trace.absolute[0], ComplexValue::ZERO);
                        assert_eq!(
                            trace.normalized[0].reason(),
                            Some(SensitivityUnavailability::ZeroOutput)
                        );
                        assert_eq!(
                            trace.phase[0].reason(),
                            Some(SensitivityUnavailability::ZeroOutput)
                        );
                    }
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sparse_adjoint_accepts_ground_and_reports_the_same_physical_probe() {
    let netlist = Netlist::parse(&format!("{CIRCUIT}.end\n")).unwrap();
    let engine = Engine::default();
    for (positive, negative, name, expected) in [
        (2, None, "V(out)", -0.00025),
        (0, Some(2), "V(0,out)", 0.00025),
        (0, None, "V(0)", 0.0),
        (2, Some(2), "V(out,out)", 0.0),
    ] {
        let result = engine
            .run_sensitivity_linearized(&netlist, positive, negative)
            .unwrap();
        assert!(
            result.output.eq_ignore_ascii_case(name),
            "{} != {name}",
            result.output
        );
        close(result.get("R1").unwrap().absolute.into(), expected.into());
    }
    for output in [
        AcSensitivityOutput::Voltage {
            positive: 99,
            negative: None,
        },
        AcSensitivityOutput::Voltage {
            positive: 0,
            negative: Some(99),
        },
    ] {
        assert!(
            engine
                .run_sensitivity_dc_complete_with_abort(
                    &netlist,
                    output.clone(),
                    &["R1".into()],
                    &NoAbort
                )
                .is_err()
        );
        assert!(
            engine
                .run_sensitivity_ac_complete(&netlist, output, &[1000.0], &["R1".into()])
                .is_err()
        );
    }
}

fn document(body: &str, probe: &str, sweep: &str) -> AnalysisResultDocument {
    let netlist = Netlist::parse(&format!("{body}.sens {probe} R1{sweep}\n.end\n")).unwrap();
    let id = AnalysisInstanceId::new(AnalysisKind::Sensitivity, 1);
    match Engine::default()
        .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
        .unwrap()
    {
        SensitivityCardResult::Dc(result) => {
            assert_eq!(
                result.output_unit,
                if probe.starts_with('I') {
                    SignalUnit::Ampere
                } else {
                    SignalUnit::Volt
                }
            );
            AnalysisResultDocument::from_sensitivity(id, &result).unwrap()
        }
        SensitivityCardResult::Ac(result) => {
            assert_eq!(
                result.output_unit,
                if probe.starts_with('I') {
                    SignalUnit::Ampere
                } else {
                    SignalUnit::Volt
                }
            );
            AnalysisResultDocument::from_ac_sensitivity(id, &result).unwrap()
        }
    }
    .build()
    .unwrap()
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn nominal_output_units_survive_voltage_and_current_documents() {
    for (probe, unit) in [
        ("V(out)", SignalUnit::Volt),
        ("V(0,out)", SignalUnit::Volt),
        ("I(V1)", SignalUnit::Ampere),
    ] {
        for sweep in ["", " AC LIN 2 1000 2000"] {
            let result = document(CIRCUIT, probe, sweep);
            if sweep.is_empty() {
                assert_eq!(result.scalars()[0].unit(), Some(&unit));
            } else {
                assert_eq!(result.signals()[0].descriptor().unit(), &unit);
            }
            assert_eq!(
                AnalysisResultDocument::from_json(&result.to_json().unwrap()).unwrap(),
                result
            );
        }
    }
    // The display spelling is not the authority for a physical unit.
    let result = rspice_core::analysis::SensitivityResult::new(
        "Voltage-looking label V(out)",
        2.0,
        SignalUnit::Ampere,
    );
    let result = AnalysisResultDocument::from_sensitivity(
        AnalysisInstanceId::new(AnalysisKind::Sensitivity, 1),
        &result,
    )
    .unwrap()
    .build()
    .unwrap();
    assert_eq!(result.scalars()[0].unit(), Some(&SignalUnit::Ampere));
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sensitivity_nominal_metadata_cannot_claim_invalid_or_missing_units() {
    for sweep in ["", " AC LIN 2 1000 2000"] {
        let original = serde_json::to_value(document(CIRCUIT, "V(out)", sweep)).unwrap();
        let unit_path = if sweep.is_empty() {
            "/scalars/0/unit"
        } else {
            "/signals/0/descriptor/unit"
        };
        for invalid in [
            serde_json::json!({"unit":"dimensionless"}),
            serde_json::json!({"unit":"unspecified"}),
            serde_json::json!({"unit":"ohm"}),
            serde_json::Value::Null,
        ] {
            let mut raw = original.clone();
            *raw.pointer_mut(unit_path).unwrap() = invalid;
            assert!(AnalysisResultDocument::from_json(&raw.to_string()).is_err());
        }
        let mut raw = original;
        raw[if sweep.is_empty() {
            "scalars"
        } else {
            "signals"
        }] = serde_json::json!([]);
        assert!(AnalysisResultDocument::from_json(&raw.to_string()).is_err());
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn standalone_adjoint_retains_both_numeric_terminals_and_voltage_units() {
    use rspice_core::analysis::sensitivity::SensitivityAnalyzer;
    let mut dense =
        SensitivityAnalyzer::new(vec![vec![1.0, 0.0], vec![0.0, 1.0]], vec![3.0, 1.0], vec![]);
    let sparse =
        SensitivityAnalyzer::with_precomputed_adjoint(vec![3.0, 1.0], vec![1.0, -1.0], vec![])
            .unwrap();
    for result in [
        dense.analyze(0, Some(1)).unwrap(),
        sparse
            .analyze_precomputed_with_abort(0, Some(1), &NoAbort)
            .expect("NoAbort cannot cancel")
            .unwrap(),
    ] {
        assert_eq!(result.output, "V(1,2)");
        assert_eq!(result.output_value, 2.0);
        assert_eq!(result.output_unit, SignalUnit::Volt);
    }
}

struct ProgressObserver {
    values: std::sync::Mutex<Vec<f64>>,
    stopped: std::sync::atomic::AtomicBool,
    stop_at: f64,
}

impl ProgressObserver {
    fn new(stop_at: f64) -> Self {
        Self {
            values: Default::default(),
            stopped: false.into(),
            stop_at,
        }
    }
}

impl rspice_core::AbortSignal for ProgressObserver {
    fn is_aborted(&self) -> bool {
        self.stopped.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn observe_progress(&self, fraction: f64) {
        self.values.lock().unwrap().push(fraction);
        if fraction >= self.stop_at {
            self.stopped
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn run_progress_route(
    route: &str,
    netlist: &Netlist,
    abort: &dyn rspice_core::AbortSignal,
) -> Result<(), rspice_core::SimulationError> {
    let engine = Engine::default();
    let output = AcSensitivityOutput::Voltage {
        positive: 2,
        negative: None,
    };
    let filters = ["R1".into(), "PARAM:p".into()];
    match route {
        "linearized" => engine
            .run_sensitivity_linearized_with_abort(netlist, 2, None, abort)
            .map(|_| ()),
        "parameter-dc" => engine
            .run_sensitivity_with_abort(netlist, 2, "p", 1000.0, None, abort)
            .map(|_| ()),
        "parameter-ac" => engine
            .run_sensitivity_ac_with_abort(netlist, 2, "p", 1000.0, &[100.0, 1000.0], None, abort)
            .map(|_| ()),
        "output-dc" => engine
            .run_output_sensitivity_with_abort(netlist, output, "p", 1000.0, None, &mut 0, abort)
            .map(|_| ()),
        "output-ac" => engine
            .run_output_sensitivity_ac_with_abort(
                netlist,
                output,
                "p",
                1000.0,
                &[100.0, 1000.0],
                None,
                &mut 0,
                abort,
            )
            .map(|_| ()),
        "complete-dc" => engine
            .run_sensitivity_dc_complete_with_abort(netlist, output, &filters, abort)
            .map(|_| ()),
        "complete-ac" => engine
            .run_sensitivity_ac_complete_with_abort(
                netlist,
                output,
                &[100.0, 1000.0],
                &filters,
                abort,
            )
            .map(|_| ()),
        "card-dc" => engine
            .run_sensitivity_from_card_with_abort(netlist, &netlist.analyses[0], abort)
            .map(|_| ()),
        "card-ac" => engine
            .run_sensitivity_from_card_with_abort(netlist, &netlist.analyses[1], abort)
            .map(|_| ()),
        _ => unreachable!(),
    }
}

const PROGRESS_ROUTES: &[&str] = &[
    "linearized",
    "parameter-dc",
    "parameter-ac",
    "output-dc",
    "output-ac",
    "complete-dc",
    "complete-ac",
    "card-dc",
    "card-ac",
];

fn progress_deck(extra_resistor_parameters: &str) -> Netlist {
    Netlist::parse(&format!(
        "{}.sens V(out) R1 PARAM:p\n.sens V(out) R1 PARAM:p AC LIN 3 100 1000\n.end\n",
        CIRCUIT.replace(
            "R1 in out {p}",
            &format!("R1 in out {{p}}{extra_resistor_parameters}")
        )
    ))
    .unwrap()
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sensitivity_progress_completes_once_for_exact_and_refined_public_routes() {
    for extra in ["", " TC1=0.001"] {
        let netlist = progress_deck(extra);
        for route in PROGRESS_ROUTES {
            let observer = ProgressObserver::new(f64::INFINITY);
            run_progress_route(route, &netlist, &observer).unwrap();
            let values = observer.values.lock().unwrap();
            assert!(
                values.len() >= 2,
                "{route}{extra}: missing work/completion progress: {values:?}"
            );
            assert_eq!(values.last(), Some(&1.0), "{route}{extra}: {values:?}");
            assert!(
                values
                    .iter()
                    .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
            );
            assert!(
                values.windows(2).all(|pair| pair[0] < pair[1]),
                "{route}{extra}: {values:?}"
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sensitivity_observes_cancellation_from_work_and_completion_callbacks() {
    for extra in ["", " TC1=0.001"] {
        let netlist = progress_deck(extra);
        for route in PROGRESS_ROUTES {
            for stop_at in [0.05, 0.5, 1.0] {
                let observer = ProgressObserver::new(stop_at);
                assert!(
                    matches!(
                        run_progress_route(route, &netlist, &observer),
                        Err(rspice_core::SimulationError::Aborted)
                    ),
                    "{route}{extra}: did not cancel at {stop_at}"
                );
                let values = observer.values.lock().unwrap();
                assert!(values.last().is_some_and(|value| *value >= stop_at));
                assert_eq!(values.iter().filter(|value| **value >= stop_at).count(), 1);
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn unavailable_numeric_magnitude_never_reports_a_completed_sensitivity() {
    let netlist =
        Netlist::parse("Zero AC magnitude\n.param p=0\nV1 out 0 AC {p}\nR1 out 0 1k\n.end\n")
            .unwrap();
    let observer = ProgressObserver::new(f64::INFINITY);
    let error = Engine::default()
        .run_sensitivity_ac_with_abort(&netlist, 1, "p", 0.0, &[100.0], None, &observer)
        .unwrap_err();
    assert!(error.to_string().contains("unavailable"));
    assert!(
        observer
            .values
            .lock()
            .unwrap()
            .iter()
            .all(|value| *value < 1.0)
    );
}
