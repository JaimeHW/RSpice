use rspice_core::{Engine, Netlist, SimulationConfig, SpiceDialect};

#[test]
fn negative_explicit_capacitance_cannot_select_a_model_default() {
    // Negative capacitance is a valid element (ngspice, HSPICE, Spectre), and
    // an authored negative value is the value: never the model's default.
    for element in ["C1 in 0 -1n", "C1 in 0 -1n CM", "C1 in 0 CM C=-1n"] {
        let source =
            format!("Negative capacitance\nV1 in 0 1\n{element}\n.model CM C(C=1n)\n.end\n");
        let netlist = Netlist::parse(&source).unwrap();
        let circuit = Engine::default()
            .build_circuit(&netlist)
            .unwrap_or_else(|error| panic!("{element}: {error}"));
        assert_eq!(
            circuit.capacitor_storage().capacitances[0],
            -1.0e-9,
            "{element}: the authored negative value must be the resolved one"
        );
    }
}

/// A capacitor or an inductor whose value divides by zero is refused by its
/// name; a value that reads the circuit, the time or the temperature is the
/// run's to work out, and so is one whose divisor is not zero.
#[test]
fn a_capacitor_or_an_inductor_that_divides_by_zero_is_refused() {
    let build = |element: &str, n: u32| {
        let source = format!(
            "Divided\n.param n={n}\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n{element}\n.end\n"
        );
        let netlist = Netlist::parse(&source).unwrap();
        Engine::default().build_circuit(&netlist).map(drop)
    };
    for element in [
        "C2 out 0 {1u/(n-1)}",
        "C2 out 0 C={1u/(n-1)}",
        "L2 out 0 {1m/(n-1)}",
        "L2 out 0 L={1m/(n-1)}",
    ] {
        let refusal = build(element, 1).expect_err(element).to_string();
        let said = format!("The value of {} divides by zero", &element[..2]);
        assert!(refusal.contains(&said), "{element}: {refusal}");
        build(element, 2).unwrap_or_else(|error| panic!("{element}: {error}"));
    }
    for element in [
        "C2 out 0 {1u/(V(out)+n-1)}",
        "C2 out 0 {1u/(time+n-1)}",
        "C2 out 0 {1u/(temper-27+n-1)}",
        "C2 out 0 {1u*(1+V(in)/2)}",
    ] {
        build(element, 1).unwrap_or_else(|error| panic!("{element}: {error}"));
    }
}

#[test]
fn nonpositive_explicit_inductance_cannot_select_a_model_default() {
    // An authored zero is a short (ngspice 46 and Spectre) and a negative
    // inductance a valid element: either way the authored value is the
    // resolved one and never the model's default.
    for element in ["L1 in 0 0 LM", "L1 in 0 LM L=0"] {
        let source = format!("Zero inductance\nV1 in 0 1\n{element}\n.model LM L(L=1m)\n.end\n");
        let circuit = Engine::default()
            .build_circuit(&Netlist::parse(&source).unwrap())
            .unwrap_or_else(|error| panic!("{element}: {error}"));
        assert_eq!(
            circuit.inductor_storage().inductances[0],
            0.0,
            "{element}: an explicit zero must not select the model's L=1m"
        );
    }
    for element in ["L1 out 0 -1m LM", "L1 out 0 LM L=-1m"] {
        let source = format!(
            "Negative inductance\nV1 in 0 1\nR1 in out 1\n{element}\n.model LM L(L=1m)\n.end\n"
        );
        let netlist = Netlist::parse(&source).unwrap();
        let circuit = Engine::default()
            .build_circuit(&netlist)
            .unwrap_or_else(|error| panic!("{element}: {error}"));
        assert_eq!(
            circuit.inductor_storage().inductances[0],
            -1.0e-3,
            "{element}: the authored negative value must be the resolved one"
        );
    }
}

#[test]
fn a_zero_inductor_is_a_short_whose_current_is_computed() {
    // ngspice 46 on this deck: I(L1) = 1 mA and V(b) = 0 at the operating
    // point, at 1 kHz AC and through the transient, while the zero capacitor
    // stays an open (V(c) = 0).
    let source = "Zero inductor\nV1 a 0 dc 1 ac 1 sin(1 0.5 100k)\nR1 a b 1k\nL1 b 0 0\n\
                  C1 a c 0\nR2 c 0 1k\n.end\n";
    let netlist = Netlist::parse(source).unwrap();
    let engine = Engine::default();
    let close = |actual: f64, expected: f64, what: &str| {
        assert!(
            (actual - expected).abs() <= 1e-9 * expected.abs().max(1e-3),
            "{what}: {actual:e} vs {expected:e}"
        );
    };

    let op = engine
        .run_dc_op(&netlist)
        .expect("op through a zero inductor");
    close(
        op.branch_current_named("L1").expect("I(L1)"),
        1e-3,
        "OP I(L1)",
    );
    close(op.try_voltage_named("b").expect("V(b)"), 0.0, "OP V(b)");
    close(op.try_voltage_named("c").expect("V(c)"), 0.0, "OP V(c)");

    let point = engine.run_ac(&netlist, &[1e3]).expect("ac").pop().unwrap();
    let branch = |name: &str| {
        let index = point
            .branch_names
            .iter()
            .position(|b| b.eq_ignore_ascii_case(name));
        point.currents[index.unwrap_or_else(|| panic!("{name} in {:?}", point.branch_names))]
    };
    let node = |name: &str| {
        let index = point
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name));
        point.voltages[index.unwrap_or_else(|| panic!("{name} in {:?}", point.node_names))]
    };
    close(branch("L1").norm(), 1e-3, "AC |I(L1)|");
    close(node("b").norm(), 0.0, "AC |V(b)|");
    close(node("c").norm(), 0.0, "AC |V(c)|");

    let tran = engine.run_tran(&netlist, 20e-6, 0.1e-6).expect("tran");
    let l1 = tran
        .branch_names
        .iter()
        .position(|b| b.eq_ignore_ascii_case("L1"))
        .unwrap();
    let a = tran
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("a"))
        .unwrap();
    let b = tran
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("b"))
        .unwrap();
    assert!(tran.time.len() > 20, "{} points", tran.time.len());
    for (k, time) in tran.time.iter().enumerate() {
        let what = format!("tran t={time:e}");
        close(
            tran.branch_currents[l1][k],
            tran.voltages[a][k] / 1e3,
            &what,
        );
        close(tran.voltages[b][k], 0.0, &what);
    }
}

#[test]
fn infinite_explicit_reactive_values_cannot_select_model_defaults() {
    for (prefix, model) in [("C", "C(C=1n)"), ("L", "L(L=1m)")] {
        for invalid in [f64::INFINITY, f64::NEG_INFINITY] {
            let mut netlist = Netlist::parse(&format!(
                "SDK value\nV1 in 0 1\n{prefix}1 in 0 MOD\n.model MOD {model}\n.end\n"
            ))
            .unwrap();
            let element = netlist
                .elements
                .iter_mut()
                .find(|element| element.name == format!("{prefix}1"))
                .unwrap();
            match &mut element.kind {
                rspice_core::netlist::ElementKind::Capacitor { value, .. }
                | rspice_core::netlist::ElementKind::Inductor { value, .. } => *value = invalid,
                _ => unreachable!(),
            }
            let error = Engine::default()
                .build_circuit(&netlist)
                .err()
                .unwrap_or_else(|| {
                    panic!("{prefix}1={invalid}: infinity selected a model fallback")
                });
            assert!(
                matches!(error, rspice_core::SimulationError::Circuit(_)),
                "arithmetic failure must not establish a parameter boundary: {error}"
            );
        }
    }
}

#[test]
fn reactive_scaling_range_failures_do_not_establish_parameter_domains() {
    for element in ["C1 in 0 1e308 SCALE=2", "L1 in 0 1e-200 SCALE=1e-200"] {
        let netlist =
            Netlist::parse(&format!("Scaling range\nV1 in 0 1\n{element}\n.end\n")).unwrap();
        let error = Engine::default()
            .build_circuit(&netlist)
            .expect_err("unrepresentable effective value");
        assert!(
            matches!(error, rspice_core::SimulationError::Circuit(_)),
            "{element}: {error}"
        );
    }
}

#[test]
fn invalid_model_expressions_cannot_silently_select_passive_defaults() {
    let models = [
        (
            "capacitor width",
            "C1 in 0 CM L=1u",
            ".model CM C(CJ=1 DEFW={MISSING})",
        ),
        (
            "capacitor length",
            "C1 in 0 CM W=1u",
            ".model CM C(CJ=1 DEFL={MISSING})",
        ),
        (
            "capacitor TC1",
            "C1 in 0 CM",
            ".model CM C(C=1n TC1={MISSING})",
        ),
        (
            "capacitor TC2",
            "C1 in 0 CM",
            ".model CM C(C=1n TC2={MISSING})",
        ),
        (
            "resistor width",
            "R1 in 0 RM L=1u",
            ".model RM R(RSH=100 DEFW={MISSING})",
        ),
        (
            "resistor noise width",
            "R1 in 0 1k RM",
            ".model RM R(KF=1e-10 DEFW={MISSING})",
        ),
    ];
    for (name, element, model) in models {
        let source = format!("{name}\nV1 in 0 1\n{element}\n{model}\n.temp 80\n.end\n");
        let netlist = Netlist::parse(&source).expect("model expression parses");
        let error = Engine::default()
            .build_circuit(&netlist)
            .err()
            .unwrap_or_else(|| panic!("{name}: invalid model expression was silently accepted"))
            .to_string();
        assert!(
            error.contains("MISSING"),
            "{name}: lost the expression error: {error}"
        );
    }
}

#[test]
fn explicit_instance_values_do_not_evaluate_unused_model_fallbacks() {
    for (element, model) in [
        (
            "C1 in 0 CM TC1=0 TC2=0",
            ".model CM C(C=1n TC1={MISSING} TC2={MISSING})",
        ),
        (
            "C1 in 0 CM W=1u L=2u",
            ".model CM C(CJ=1 DEFW={MISSING} DEFL={MISSING})",
        ),
        (
            "R1 in 0 RM W=1u L=2u",
            ".model RM R(RSH=100 DEFW={MISSING})",
        ),
    ] {
        let netlist =
            Netlist::parse(&format!("override\nV1 in 0 1\n{element}\n{model}\n.end\n")).unwrap();
        Engine::default()
            .build_circuit(&netlist)
            .unwrap_or_else(|error| panic!("{element}: unused fallback evaluated: {error}"));
    }
}

#[test]
fn xyce_capacitor_default_width_preserves_expression_errors_and_instance_precedence() {
    let engine = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        ..SimulationConfig::default()
    });
    for (width, should_build) in [("", false), ("W=2u", true)] {
        let netlist = Netlist::parse(&format!(
            "Xyce default width\nV1 in 0 1\nC1 in 0 CM L=1u {width}\n.model CM C(CJ=1 DEFW={{MISSING}})\n.end\n"
        )).unwrap();
        match engine.build_circuit(&netlist) {
            Ok(_) => assert!(
                should_build,
                "invalid DEFW expression was silently accepted"
            ),
            Err(error) => {
                assert!(!should_build, "explicit width must override DEFW: {error}");
                assert!(error.to_string().contains("MISSING"), "{error}");
            }
        }
    }
}
