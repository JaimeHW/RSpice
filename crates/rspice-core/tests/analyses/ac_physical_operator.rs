//! Physical AC-operator regressions.
//!
//! These cases deliberately exercise weak, ideal, floating, and dependent
//! equations through the public engine boundary. A solver conditioning term
//! must never become a hidden shunt or series element that changes them.

use rspice_core::Complex64;
use rspice_core::analysis::ac::AcResult;
use rspice_core::engine::{Engine, SimulationConfig, SimulationErrorCode};
use rspice_core::netlist::Netlist;

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).expect("AC regression deck parses")
}

fn solve_one(deck: &str) -> AcResult {
    Engine::new(SimulationConfig::default())
        .run_ac(&parse(deck), &[1.0e3])
        .expect("physical AC operator solves")
        .pop()
        .expect("one requested AC point")
}

#[test]
fn nonlinear_control_voltages_keep_their_dc_value_and_ac_slope() {
    let engine = Engine::default();
    for rail in [0., 1e12, 1e18, -1e18] {
        let deck = format!(
            "Floating controls\nV1 c d 0.2 AC 1\nV2 d 0 {rail}\nV3 d e 0.3\n\
             Bv v 0 V={{sin(V(d,c))+V(c,d)*V(d,e)}}\n\
             Bi 0 i I={{1m*(V(c)-V(d))^2}}\nRi i 0 1\n.end\n"
        );
        let op = engine.run_dc_op(&parse(&deck)).unwrap();
        let ac = solve_one(&deck);
        for (node, dc, slope) in [
            ("v", -0.2_f64.sin() + 0.06, -0.2_f64.cos() + 0.3),
            ("i", 40e-6, 0.4e-3),
        ] {
            let bias = op.try_voltage_named(node).unwrap();
            let gain = voltage(&ac, node);
            assert!(
                (bias / dc - 1.).abs() < 1e-10,
                "{node} at {rail}: {bias} vs {dc}"
            );
            assert!(
                (gain.re / slope - 1.).abs() < 1e-10 && gain.im == 0.,
                "{node} at {rail}: {gain} vs {slope}"
            );
        }
    }
}

#[test]
fn behavioral_ac_transfer_preserves_finite_analytic_ratios() {
    for (expression, expected) in [
        ("V(in)/1e200", 1e-200_f64),
        ("(1e-200*V(in))/1e-200", 1.0),
        ("atan2(1e200*V(in),1e200)", 0.5),
        ("atan2(1e-200*V(in),1e-200)", 0.5),
        ("atan(1e200*V(in))", 1e-200),
    ] {
        let point = solve_one(&format!(
            "Behavioral ratio\nV1 in 0 DC 1 AC 1\nB1 out 0 V={{{expression}}}\n.end\n"
        ));
        let actual = voltage(&point, "out");
        assert!(
            (actual.re / expected - 1.0).abs() < 1e-12 && actual.im == 0.0,
            "{expression}: {actual}, expected {expected}"
        );
    }
}

#[test]
fn behavioral_ac_transfer_retains_derivatives_through_nested_scales() {
    for (expression, expected) in [
        ("1e-200*(1e200*(1e200*V(in)))", 1e200_f64),
        ("1e200*(1e-200*(1e-200*V(in)))", 1e-200),
    ] {
        let point = solve_one(&format!(
            "Nested derivative\nV1 in 0 DC 0 AC 1\nB1 out 0 V={{{expression}}}\n.end\n"
        ));
        let actual = voltage(&point, "out");
        assert!(
            (actual.re / expected - 1.0).abs() < 1e-12 && actual.im == 0.0,
            "{expression}: {actual}, expected {expected}"
        );
    }
}

#[test]
fn behavioral_ac_transfer_preserves_primitive_derivative_coefficients() {
    let mut failures = Vec::new();
    for (expression, expected) in [
        ("asinh(1e200*(1+V(in)))", 1.0_f64),
        ("log10(1e308*(1+V(in)))", 1.0 / std::f64::consts::LN_10),
        ("pow(1e-300*(1+V(in)),-0.03)*1e-9", -0.03),
        ("tanh(20+1e15*V(in))", 1e15 / 20.0_f64.cosh().powi(2)),
        ("tanh(-20+1e15*V(in))", 1e15 / 20.0_f64.cosh().powi(2)),
        (
            "tanh(400+1e300*V(in))",
            (1e300 / 400.0_f64.cosh()) / 400.0_f64.cosh(),
        ),
    ] {
        let point = solve_one(&format!(
            "Primitive derivative\nV1 in 0 DC 0 AC 1\nB1 out 0 V={{{expression}}}\n.end\n"
        ));
        let actual = voltage(&point, "out");
        if !((actual.re / expected - 1.0).abs() < 1e-12 && actual.im == 0.0) {
            failures.push(format!("{expression}: {actual}, expected {expected}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn voltage(point: &AcResult, node: &str) -> Complex64 {
    let index = point
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("missing node {node:?} in {:?}", point.node_names));
    point.voltages[index]
}

fn branch_current(point: &AcResult, branch: &str) -> Complex64 {
    let index = point
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(branch))
        .unwrap_or_else(|| panic!("missing branch {branch:?} in {:?}", point.branch_names));
    point.currents[index]
}

#[test]
fn nonzero_current_excitations_have_no_absolute_amplitude_cutoff() {
    for magnitude in [1e-14, 1e-15, 1e-16, 1e-30, 1e-300] {
        for phase in [0.0_f64, 37.0, -90.0] {
            let point = solve_one(&format!(
                "small current excitation\nI1 0 out DC 0 AC {magnitude} {phase}\nR1 out 0 1\n.end\n"
            ));
            let scaled = voltage(&point, "out") / magnitude;
            let expected = Complex64::from_polar(1.0, phase.to_radians());
            assert!(
                (scaled - expected).norm() < 1e-14,
                "magnitude={magnitude}, phase={phase}: {scaled}"
            );
        }
    }
}

#[test]
fn tied_current_terminals_cannot_erase_other_ac_excitations() {
    for terminals in ["out out", "0 0"] {
        let point = solve_one(&format!(
            "tied AC current terminals\nI1 0 out DC 0 AC 1 37\nI2 {terminals} DC 0 AC 1e100 37\nR1 out 0 1\n.end\n"
        ));
        let expected = Complex64::from_polar(1.0, 37.0_f64.to_radians());
        assert!((voltage(&point, "out") - expected).norm() < 1e-14);
    }
}

#[test]
fn tied_admittance_terminals_preserve_the_physical_rc_response() {
    use rspice_core::engine::SpiceDialect;
    let frequency = 1e6;
    let expected =
        Complex64::new(1.0, 0.0) / Complex64::new(1.0, std::f64::consts::TAU * frequency * 1e-9);
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for terminals in ["out out", "0 0"] {
            for device in [
                format!("R2 {terminals} 1e-16"),
                format!("R2 {terminals} 1e-20"),
                format!("C2 {terminals} 1e6"),
                format!("D2 {terminals} dm\n.model dm D(IS=1e20 CJO=1e20)"),
            ] {
                let netlist = parse(&format!(
                    "tied admittance\nI1 0 out DC 0 AC 1\nR1 out 0 1\nC1 out 0 1n\n{device}\n.end\n"
                ));
                let result = engine
                    .run_ac(&netlist, &[frequency])
                    .unwrap_or_else(|error| panic!("{dialect:?}, {device}: {error}"));
                let actual = voltage(&result[0], "out");
                assert!(
                    (actual - expected).norm() < 1e-14,
                    "{dialect:?}, {device}: {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn tied_bjt_terminals_preserve_dc_ac_and_transient_substrate_loading() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: dialect,
            locked_time_grid: Some(std::sync::Arc::new(
                (0..=8).map(|i| f64::from(i) * 0.25e-9).collect(),
            )),
            ..Default::default()
        });
        for kind in ["NPN", "PNP"] {
            for substrate in ["0", "out"] {
                // What the legacy Gummel-Poon substrate branch puts between
                // `out` and ground on this deck. `3142c202a` ("Correct legacy
                // BJT GMIN placement, scaling and substrate routing") routed
                // that branch through GMIN; before it, the branch stamped
                // nothing and the BJT and capacitor decks agreed on a flat 1 V.
                // It is one junction GMIN when the substrate is ground, nothing
                // when the substrate is `out` (the branch then spans a single
                // node), and nothing under Xyce, whose Gummel-Poon omits the
                // substrate parallel outright -- the `!self.xyce_compatibility`
                // guard on `bjt::intrinsic::branches::ibcp_branch`.
                //
                // Zeroing `junction_gmin_target` to make the two decks agree
                // again is not the fix: with no ISS on the card, that
                // conductance is the only thing holding the BJT's substrate
                // internal node, and the DC matrix is singular without it.
                let substrate_gmin = if substrate == "0" && dialect != SpiceDialect::Xyce {
                    rspice_core::engine::ConvergenceConfig::default().junction_gmin_target
                } else {
                    0.0
                };
                let solve = |device: &str, junction_leak: f64| {
                    let netlist = parse(&format!(
                        "tied BJT\nI1 0 out DC 1 PWL(0 1 2n 2) AC 1\nR1 out 0 1\n{device}\n.end\n"
                    ));
                    let dc = engine.run_dc_op(&netlist).unwrap();
                    // 1 A into R1 = 1 ohm, in parallel with the conditioning
                    // conductances between `out` and ground: the global nodal
                    // floor, which every node of both decks carries, plus the
                    // substrate branch above, which only the BJT has.
                    let convergence = rspice_core::engine::ConvergenceConfig::default();
                    let leak = convergence.gmin_target + junction_leak;
                    let expected_dc = 1.0 / (1.0 + leak);
                    let dc_out = dc.try_voltage_named("out").unwrap();
                    assert!(
                        (dc_out - expected_dc).abs() < 1e-14,
                        "{dialect:?}, {kind}, sub={substrate}, {device}: \
                         dc {dc_out:.17e} vs {expected_dc:.17e}"
                    );
                    let ac = engine.run_ac(&netlist, &[1e6]).unwrap();
                    let tran = engine.run_tran(&netlist, 2e-9, 0.25e-9).unwrap();
                    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                    (voltage(&ac[0], "out"), tran)
                };
                let (expected_ac, expected_tran) = solve(&format!("C1 out {substrate} 1n"), 0.0);
                for isat in [1e-14, 1e20] {
                    let cjs = if substrate == "out" { 1e20 } else { 1e-9 };
                    let (actual_ac, actual_tran) = solve(
                        &format!(
                            "Q1 out out out {substrate} qm\n.model qm {kind}(IS={isat} CJE=1e20 CJC=1e20 CJS={cjs} MJS=0)"
                        ),
                        substrate_gmin,
                    );
                    // The same substrate GMIN, now as an admittance: the
                    // reference solves 1/Y for Y = 1/R1 + jwC1 and the BJT
                    // solves 1/(Y + g), so the two agree only after that load
                    // is applied. The nodal floor is on both decks and cancels.
                    let loaded_ac =
                        expected_ac / (Complex64::new(1.0, 0.0) + expected_ac * substrate_gmin);
                    assert!(
                        (actual_ac - loaded_ac).norm() < 1e-14,
                        "{dialect:?}, {kind}, {substrate}, IS={isat}: {actual_ac} vs {loaded_ac}"
                    );
                    assert_eq!(actual_tran.time, expected_tran.time);
                    for (actual, expected) in actual_tran
                        .try_voltage_waveform_named("out")
                        .unwrap()
                        .iter()
                        .zip(expected_tran.try_voltage_waveform_named("out").unwrap())
                    {
                        assert!(
                            (actual - expected).abs() < 1e-10,
                            "{dialect:?}, {kind}, {substrate}, IS={isat}: {actual} vs {expected}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn partially_tied_bjt_matches_its_independent_diode_and_charge() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        // A dialect's diode and Gummel-Poon BJT read the same k/q pair, so the
        // comparison isolates terminal and charge topology.
        let engine = Engine::new(SimulationConfig {
            spice_dialect: dialect,
            tolerance: 1e-12,
            convergence_config: rspice_core::engine::ConvergenceConfig {
                voltage_reltol: 1e-10,
                voltage_abstol: 1e-12,
                current_abstol: 1e-15,
                residual_reltol: 1e-10,
                junction_gmin_target: 0.0,
                ..Default::default()
            },
            locked_time_grid: Some(std::sync::Arc::new(
                (0..=8).map(|i| f64::from(i) * 0.25e-9).collect(),
            )),
            ..Default::default()
        });
        for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
            for (terminals, parameters, isat, cap, direction, drive) in [
                (
                    "out out 0",
                    "IS=1e-6 BF=100 CJE=1n CJC=1e20",
                    1.01e-6,
                    1e-9,
                    1.0,
                    1e-4,
                ),
                (
                    "0 out 0",
                    "IS=1e20 BF=1e20 BR=1e20 CJE=1n CJC=2n",
                    2.0,
                    3e-9,
                    1.0,
                    1.0,
                ),
                (
                    "out 0 0",
                    "IS=1e-6 BR=1 CJE=1e20 CJC=1n",
                    2e-6,
                    1e-9,
                    -1.0,
                    1e-4,
                ),
            ] {
                let sign = polarity * direction;
                let diode_nodes = if sign > 0.0 { "out 0" } else { "0 out" };
                let solve = |device: &str| {
                    let netlist = parse(&format!(
                        "partial BJT tie\nI1 0 out DC {} PWL(0 {} 2n {}) AC 1\nR1 out 0 1\n{device}\n.end\n",
                        sign * drive,
                        sign * drive,
                        sign * drive * 2.0,
                    ));
                    (
                        engine.run_ac(&netlist, &[1e6]).unwrap(),
                        engine.run_tran(&netlist, 2e-9, 0.25e-9).unwrap(),
                    )
                };
                let (expected_ac, expected_tran) = solve(&format!(
                    "D1 {diode_nodes} dm\n.model dm D(IS={isat} N=1 CJO={cap} M=0)"
                ));
                let (actual_ac, actual_tran) = solve(&format!(
                    "Q1 {terminals} qm\n.model qm {kind}({parameters} MJE=0 MJC=0)"
                ));
                assert!(
                    (voltage(&actual_ac[0], "out") - voltage(&expected_ac[0], "out")).norm()
                        < 1e-10,
                    "{dialect:?}, {kind}, {terminals}: {} vs {}; initial {:?} vs {:?}",
                    voltage(&actual_ac[0], "out"),
                    voltage(&expected_ac[0], "out"),
                    actual_tran
                        .try_voltage_waveform_named("out")
                        .unwrap()
                        .first(),
                    expected_tran
                        .try_voltage_waveform_named("out")
                        .unwrap()
                        .first()
                );
                assert_eq!(actual_tran.time, expected_tran.time);
                for (actual, expected) in actual_tran
                    .try_voltage_waveform_named("out")
                    .unwrap()
                    .iter()
                    .zip(expected_tran.try_voltage_waveform_named("out").unwrap())
                {
                    assert!(
                        (actual - expected).abs() < 1e-10,
                        "{dialect:?}, {kind}, {terminals}: {actual} vs {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn classic_mos_gate_slope_retains_a_small_unlimited_drain_bias() {
    for (kind, p) in [("NMOS", 1.), ("PMOS", -1.)] {
        for level in [1, 3, 6, 9] {
            let channel = if level == 6 {
                "KC=500u KV=1 NC=1 NV=1"
            } else {
                "KP=1m"
            };
            for drop in [1e-12_f64, -1e-16, 2_f64.powi(-50)] {
                let point = solve_one(&format!(
                    "Small drain bias\nVD d 0 {}\nVG g 0 {} AC 1\nM1 d g 0 0 mm W=10u L=1u\n\
                     .model mm {kind}(LEVEL={level} VTO={} {channel})\n.end\n",
                    p * drop,
                    p * 1.5,
                    p * 0.3
                ));
                let gm = -branch_current(&point, "VD").re;
                let expected = if level == 6 {
                    // KC (W/L) (Vds / Vdsat)^2 when NC = NV = 1.
                    let overdrive = 1.2 - drop.min(0.);
                    0.005 * (drop / overdrive).powi(2) * drop.signum()
                } else {
                    0.01 * drop
                };
                assert!(
                    (gm / expected - 1.).abs() < 1e-9,
                    "{kind}{level}: {gm} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn level6_body_slope_survives_square_root_clamping() {
    let engine = Engine::new(SimulationConfig::default());
    for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
        // The local body bias exceeds 2 PHI in saturation and both channel directions.
        for (drain, body) in [(2.0, 0.25), (0.25, 0.25), (-0.25, 0.0)] {
            let deck = |vb: f64| {
                format!(
                    "Body slope\nVD d 0 {}\nVG g 0 {}\nVB b 0 {vb} AC 1\nM1 d g 0 b m W=10u L=1u\n\
                 .model m {kind}(LEVEL=6 VTO={} KC=500u KV=1 NC=1 NV=1 PHI=.1 GAMMA=.1 GAMMA1=.3 IS=0)\n.end\n",
                    p * drain,
                    p * 1.5,
                    p * 0.3,
                )
            };
            let current = |v| {
                engine
                    .run_dc_op(&parse(&deck(v)))
                    .unwrap()
                    .branch_current_named("VD")
                    .unwrap()
            };
            let bias = p * body;
            let expected = (current(bias + 1e-6) - current(bias - 1e-6)) / 2e-6;
            assert!(expected.abs() > 1e-5);
            let text = deck(bias);
            let ac = branch_current(&solve_one(&text), "VD").re;
            let sensitivity = engine
                .run_sensitivity_dc_complete_with_abort(
                    &parse(&text),
                    rspice_core::analysis::AcSensitivityOutput::BranchCurrent("VD".into()),
                    &["VB".into()],
                    &rspice_core::NoAbort,
                )
                .unwrap();
            for slope in [ac, sensitivity.get("VB").unwrap().absolute] {
                assert!(
                    (slope / expected - 1.0).abs() < 1e-7,
                    "{kind} {drain} V: {slope} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn reverse_mos_channel_retains_small_output_conductance_beside_large_transconductance() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for (kind, polarity) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for kp in [1.0, 1e12, 1e16, 1e20] {
                for terminals in ["out 0 0 0", "0 0 out 0"] {
                    let netlist = parse(&format!(
                        "MOS output slope\nV1 out 0 DC {} AC 1\nM1 {terminals} mm W=1 L=1\n.model mm {kind}(LEVEL=1 KP={kp} VTO={} LAMBDA={} IS=0)\n.end\n",
                        2.0 * polarity,
                        -polarity,
                        1.0 / kp,
                    ));
                    let dc = engine.run_dc_op(&netlist).unwrap();
                    let source = dc
                        .branch_names
                        .iter()
                        .position(|name| name.eq_ignore_ascii_case("V1"))
                        .unwrap();
                    let expected_dc = -polarity * (0.5 * kp + 1.0);
                    assert!(
                        (dc.branch_currents[source] - expected_dc).abs()
                            < 1e-10 * expected_dc.abs()
                    );
                    let ac = engine.run_ac(&netlist, &[1e6]).unwrap();
                    let current = branch_current(&ac[0], "V1");
                    // At unit overdrive in saturation, gds = KP*LAMBDA/2.
                    assert!(
                        (current.re + 0.5).abs() < 1e-10,
                        "{dialect:?}, {kind}, KP={kp}, {terminals}: {current}"
                    );
                    assert!(current.im.abs() < 1e-12);
                }
            }
        }
    }
}

#[test]
fn tied_mos_terminals_preserve_dc_ac_and_transient_at_large_scale() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for (kind, vto) in [("NMOS", -1), ("PMOS", 1)] {
            for terminals in ["out out out out", "0 0 0 0"] {
                for level in [1, 2, 3] {
                    let netlist = parse(&format!(
                        "tied MOS\nI1 0 out DC 1 AC 1\nR1 out 0 1\nM1 {terminals} mm W=1 L=1\n.model mm {kind}(LEVEL={level} KP=1e20 VTO={vto} IS=1e20 CGSO=1e20 CGDO=1e20 CGBO=1e20 CBD=1e20 CBS=1e20)\n.end\n"
                    ));
                    let dc = engine.run_dc_op(&netlist).unwrap_or_else(|error| {
                        panic!("{dialect:?}, {kind}, level {level}, {terminals}: {error}")
                    });
                    assert!((dc.try_voltage_named("out").unwrap() - 1.0).abs() < 1e-12);
                    let ac = engine.run_ac(&netlist, &[1e6]).unwrap();
                    assert!((voltage(&ac[0], "out") - Complex64::new(1.0, 0.0)).norm() < 1e-12);
                    let tran = engine.run_tran(&netlist, 2e-9, 1e-9).unwrap();
                    assert_eq!(tran.time.last().copied(), Some(2e-9));
                    assert!(
                        tran.try_voltage_waveform_named("out")
                            .unwrap()
                            .iter()
                            .all(|v| (v - 1.0).abs() < 1e-12)
                    );
                    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                }
            }
        }
    }
}

#[test]
fn tied_mos_channel_preserves_active_gate_and_body_loading() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: dialect,
            locked_time_grid: Some(std::sync::Arc::new(
                (0..=8).map(|i| f64::from(i) * 0.25e-9).collect(),
            )),
            ..Default::default()
        });
        let solve = |kp| {
            let netlist = parse(&format!(
                "tied MOS channel\nI1 0 out DC 1 PWL(0 1 2n 2) AC 1\nR1 out 0 1\nM1 out 0 out 0 mm W=1 L=1\n.model mm NMOS(LEVEL=1 KP={kp} VTO=-2 IS=1e-14 CGSO=1n CGDO=2n CBS=1n CBD=2n)\n.end\n"
            ));
            (
                engine.run_ac(&netlist, &[1e6]).unwrap()[0].voltages[0],
                engine.run_tran(&netlist, 2e-9, 0.25e-9).unwrap(),
            )
        };
        let (expected_ac, expected_tran) = solve(1.0);
        assert!(
            expected_ac.im.abs() > 1e-3,
            "gate and body charge must load the circuit"
        );
        let (actual_ac, actual_tran) = solve(1e20);
        assert!((actual_ac - expected_ac).norm() < 1e-12, "{dialect:?}");
        assert_eq!(actual_tran.time, expected_tran.time);
        for (actual, expected) in actual_tran
            .try_voltage_waveform_named("out")
            .unwrap()
            .iter()
            .zip(expected_tran.try_voltage_waveform_named("out").unwrap())
        {
            assert!(
                (actual - expected).abs() < 1e-12,
                "{dialect:?}: {actual} vs {expected}"
            );
        }
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}

#[test]
fn waveform_bias_is_retained_when_linearizing_a_nonlinear_ac_circuit() {
    for waveform in [
        "SIN(.65 .05 1meg)",
        "PULSE(.65 .7 0 1n 1n 5n 10n)",
        "PWL(0 .65 20n .7)",
    ] {
        let deck = |dc: &str| {
            format!(
                "biased diode\nV1 in 0 {waveform} AC 1 {dc}\nR1 in out 100\nD1 out 0 dm\n.model dm D IS=1e-14\n.end\n"
            )
        };
        let implicit = solve_one(&deck(""));
        let explicit = solve_one(&deck("DC .65"));
        let expected = voltage(&explicit, "out");
        assert!(expected.norm() < 0.8, "diode must load the biased circuit");
        assert!(
            (voltage(&implicit, "out") - expected).norm() < 1e-12,
            "{waveform}"
        );
    }
}

fn assert_solver_singular(deck: &str) {
    let error = Engine::new(SimulationConfig::default())
        .run_ac(&parse(deck), &[1.0e3])
        .expect_err("an underdetermined physical AC operator must not be regularized");
    assert_eq!(
        error.descriptor().code,
        SimulationErrorCode::SolverError,
        "singularity must cross the public API as a solver error: {error}"
    );
    assert!(
        error.to_string().to_ascii_lowercase().contains("singular"),
        "solver error must identify the singular operator: {error}"
    );
}

#[test]
fn vbic_overlap_capacitance_has_positive_admittance_for_both_polarities() {
    // With transport and junction capacitances negligible, Cbeo and the
    // authored resistor form an ordinary 1 ms RC low-pass for either BJT type.
    let expected = Complex64::new(1.0, 0.0) / Complex64::new(1.0, 2.0 * std::f64::consts::PI);
    for kind in ["NPN", "PNP"] {
        let point = solve_one(&format!(
            "VBIC overlap-capacitance orientation\n\
             V1 in 0 DC 0 AC 1\nR1 in out 1k\nQ1 0 out 0 qmod\n\
             .model qmod {kind} LEVEL=4 IS=1e-30 IBEI=0 IBEN=0 IBCI=0 IBCN=0 ISP=0 CBEO=1u\n.end\n"
        ));
        let actual = voltage(&point, "out");
        assert!(
            (actual - expected).norm() < 1e-8,
            "{kind} overlap capacitor must produce the passive RC response: {actual:?}, expected {expected:?}"
        );
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_early_voltage_cutoff_and_thermal_derivatives_match_xyce710() {
    // Xyce 7.10 differentiates the inactive reciprocal branch at exactly
    // zero Early voltage; a temperature probe must not turn it back on.
    for (level, rise, tolerance, expected) in [
        (
            11,
            20.0,
            2e-7,
            [
                Complex64::new(-8.663038807350953e-6, 6.275760707091533e-6),
                Complex64::new(4.317831416641038e-7, -4.178850145275066e-7),
                Complex64::new(-0.0008111544184809163, -0.000639322846682267),
            ],
        ),
        (
            12,
            20.0,
            2e-7,
            [
                Complex64::new(-8.6629450754821e-6, 6.275692403772111e-6),
                Complex64::new(4.3177660764799645e-7, -4.178801743108376e-7),
                Complex64::new(-0.0008111542711349811, -0.0006393229527764979),
            ],
        ),
        (
            11,
            19.99999,
            2e-6,
            [
                Complex64::new(5.5688894178522316e-5, -4.029266538390741e-5),
                Complex64::new(-3.828244129547701e-6, 2.6916652185934493e-6),
                Complex64::new(-0.0009240107317768997, -0.0005576729057381911),
            ],
        ),
    ] {
        let substrate = if level == 12 { " 0" } else { "" };
        let netlist = parse(&format!(
            "VBIC Early voltage cutoff\nVc c 0 1.8\nVb b 0 0.7\nVth th 0 DC {rise} AC 1\nQ1 c b 0{substrate} th vm SW_ET=1\n\
             .model vm NPN(LEVEL={level} VEF=5 VER=3 TCVEF=-0.05 TCVER=-0.05 IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 AVC1=0.05 AVC2=0.3 TAVC=0.01 TD=1n RTH=1000 TCRTH=0.005 TMAXCLIP=100 CTH=1p GMIN=1u TNOM=27)\n.temp 27\n.end\n"
        ));
        let point = Engine::default()
            .run_ac(&netlist, &[1e8])
            .unwrap()
            .pop()
            .unwrap();
        for (branch, expected) in ["vc", "vb", "vth"].into_iter().zip(expected) {
            let actual = branch_current(&point, branch);
            assert!(
                (actual - expected).norm() < tolerance * expected.norm(),
                "{level} rise={rise} {branch}: {actual:?} != {expected:?}"
            );
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_near_early_cutoff_with_transit_current_scaling_matches_xyce710() {
    // Xyce 7.10 references, including the physically generated heat. TCVEF
    // and TCVER sit just short of the Early-voltage cutoff at 20 K rise.
    let expected = [
        Complex64::new(3.786701877360067e-5, -2.7352104484429096e-5),
        Complex64::new(-7.534236549061291e-7, 4.65210834241494e-5),
        Complex64::new(-0.0030220360332668655, -0.0018688434659563766),
    ];
    for level in [11, 12] {
        let substrate = if level == 12 { " 0" } else { "" };
        for (kind, p) in [("NPN", 1.0), ("PNP", -1.0)] {
            let netlist = parse(&format!(
                "VBIC Early slopes and scaled transit current\nVc c 0 {}\nVb b 0 {}\nVth th 0 DC 20 AC 1\nQ1 c b 0{substrate} th vm SW_ET=1 M=3\n\
                 .model vm {kind}(LEVEL={level} IS=1e-16 IBEI=1e-18 IBCI=1e-18 ISP=0 IBEIP=0 VEF=5 VER=3 TCVEF=-0.049999995000000005 TCVER=-0.049999995000000005 RCX=1 RCI=1 RBX=1 RBI=1 RE=1 RBP=0 RS=0 GMIN=0 TNOM=27 RTH=1000 TMAXCLIP=100 CTH=1p CJE=1p CJC=1p TF=1n TR=2n QTF=0.3 XTF=2 VTF=2 ITF=1e-4 TD=1n QBM=1 NKF=0.4 IKF=1e-4 IKR=2e-4 AVC1=0.05 AVC2=0.3 TAVC=0.01)\n.temp 27\n.options gmin=0\n.end\n",
                p * 0.6,
                p * 0.7
            ));
            let point = Engine::default()
                .run_ac(&netlist, &[1e8])
                .unwrap()
                .pop()
                .unwrap();
            for ((branch, polarity), expected) in [("Vc", p), ("Vb", p), ("Vth", 1.0)]
                .into_iter()
                .zip(expected)
            {
                let actual = branch_current(&point, branch);
                let expected = polarity * expected;
                assert!(
                    (actual - expected).norm() <= (2e-6 * expected.norm()).max(1e-15),
                    "LEVEL={level} {kind} {branch}: {actual:?} != {expected:?}"
                );
            }
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_delayed_avalanche_heat_and_clipped_temperature_match_xyce710() {
    for (level, kind, polarity, rise, drive_base, multiplier, expected) in [
        (
            11,
            "NPN",
            1.0,
            20.0,
            true,
            1,
            [
                Complex64::new(-0.0037142943763058055, 0.00268656085433121),
                Complex64::new(0.00016865091916015706, -0.00017907067371343544),
                Complex64::new(0.006562379107882372, -0.004710659636530188),
            ],
        ),
        (
            12,
            "PNP",
            -1.0,
            74.0,
            false,
            3,
            [
                Complex64::new(3.458083802410476e-5, -2.3971443485324468e-5),
                Complex64::new(-1.2882306894777684e-6, 1.321168637960378e-6),
                Complex64::new(-0.002056839994804803, -0.001927181953865983),
            ],
        ),
    ] {
        let substrate = if level == 12 { " 0" } else { "" };
        let netlist = parse(&format!(
            "Delayed VBIC avalanche and heat\nVc c 0 {}\nVb b 0 DC {} AC {}\nVth th 0 DC {rise} AC {}\nQ1 c b 0{substrate} th vm SW_ET=1 M={multiplier}\n\
             .model vm {kind}(LEVEL={level} VEF=5 VER=3 TCVEF=0.05 TCVER=-0.02 IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 AVC1=0.05 AVC2=0.3 TAVC=0.01 TD=1n RTH=1000 TCRTH=0.005 TMAXCLIP=100 CTH=1p GMIN=1u TNOM=27)\n.temp 27\n.end\n",
            polarity * 1.8,
            polarity * 0.7,
            u8::from(drive_base),
            u8::from(!drive_base),
        ));
        let point = Engine::default()
            .run_ac(&netlist, &[1e8])
            .unwrap()
            .pop()
            .unwrap();
        for (branch, expected) in ["vc", "vb", "vth"].into_iter().zip(expected) {
            let actual = branch_current(&point, branch);
            assert!(
                (actual - expected).norm() < 2e-7 * expected.norm(),
                "{level} {kind} {branch}: {actual:?} != {expected:?}"
            );
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic_tnf_thermal_derivatives_match_xyce710() {
    for (tnf, collector, base, expected) in [
        (
            -0.001,
            -0.5,
            0.1,
            [
                Complex64::new(2.8129342311083413e-7, 3.1081440800174e-7),
                Complex64::new(-3.378869297428202e-8, -3.1098483294827837e-7),
                Complex64::new(-0.0029998561029066935, -0.0018849556961110332),
            ],
        ),
        (
            0.001,
            1.8,
            0.7,
            [
                Complex64::new(-1.084013990699429e-6, 7.885275583603683e-7),
                Complex64::new(-8.501427197947536e-7, -9.013856542434545e-7),
                Complex64::new(-0.0029974552824991404, -0.0018863758535638618),
            ],
        ),
    ] {
        for level in [11, 12] {
            let substrate = if level == 12 { " 0" } else { "" };
            for (kind, p) in [("NPN", 1.0), ("PNP", -1.0)] {
                let netlist = parse(&format!(
                    "VBIC TNF thermal derivative\nVc c 0 {}\nVb b 0 {}\nVth th 0 DC 20 AC 1\nQ1 c b 0{substrate} th vm SW_ET=1 M=3 TRISE=20\n\
                     .model vm {kind}(LEVEL={level} IS=1e-16 NF=1.1 NR=1.2 ISRR=0.7 TNF={tnf} XISR=1.8 DEAR=0.1 IBEI=1e-18 IBCI=1e-18 IBEIP=0 ISP=0 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 GMIN=0 TNOM=27 RTH=1000 CTH=1p TD=1n TF=1n TR=2n)\n.temp 27\n.options gmin=0\n.end\n",
                    p * collector,
                    p * base
                ));
                let point = Engine::default()
                    .run_ac(&netlist, &[1e8])
                    .unwrap()
                    .pop()
                    .unwrap();
                for ((branch, polarity), expected) in [("Vc", p), ("Vb", p), ("Vth", 1.0)]
                    .into_iter()
                    .zip(expected)
                {
                    let actual = branch_current(&point, branch);
                    assert!(
                        (actual - polarity * expected).norm() < 2e-6 * expected.norm(),
                        "LEVEL={level} {kind} TNF={tnf} {branch}: {actual:?} != {:?}",
                        polarity * expected
                    );
                }
            }
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_reverse_charge_and_delay_match_xyce710() {
    // Independent 100 MHz Xyce 7.10 currents with signed transport,
    // a local temperature rise and both forms of the active qb floor.
    for (qbm, expected) in [
        (
            0,
            [
                Complex64::new(-1.2335268095787588e-6, 1.4925871005433984e-6),
                Complex64::new(-2.5912605394751154e-11, -4.08970566366307e-6),
            ],
        ),
        (
            1,
            [
                Complex64::new(-1.2339551736312433e-6, 1.4936538192949223e-6),
                Complex64::new(-2.595701431573616e-11, -4.092821900053193e-6),
            ],
        ),
    ] {
        for level in [11, 12] {
            let substrate = if level == 12 { " 0" } else { "" };
            for (kind, p) in [("NPN", 1.0), ("PNP", -1.0)] {
                let netlist = parse(&format!(
                    "VBIC reverse charge and delay\nVc c 0 {p}\nVb b 0 DC {} AC 1\nVth th 0 20\nQ1 c b 0{substrate} th vm SW_ET=0 M=3\n\
                     .model vm {kind}(LEVEL={level} IS=1e-8 ISRR=0.7 IBEI=0 IBCI=0 IBEIP=0 ISP=0 RCX=1 RCI=1 RBX=1 RBI=1 RE=1 RBP=10 RS=10 GMIN=0 TNOM=27 IKF=1e-10 IKR=1e-10 QBM={qbm} NKF=0.4 VEF=3 VER=4 TF=2n TR=1n TD=1n QTF=0.5 XTF=10 ITF=1e-3)\n.temp 27\n.options gmin=0\n.end\n",
                    -0.1 * p
                ));
                let point = Engine::default()
                    .run_ac(&netlist, &[1e8])
                    .unwrap()
                    .pop()
                    .unwrap();
                for (branch, expected) in ["Vc", "Vb"].into_iter().zip(expected) {
                    let actual = branch_current(&point, branch);
                    assert!(
                        (actual - expected).norm() < 2e-6 * expected.norm(),
                        "LEVEL={level} {kind} QBM={qbm} {branch}: {actual:?} != {expected:?}"
                    );
                }
            }
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_intrinsic_avalanche_uses_delayed_forward_transport() {
    // Xyce 7.10 at 100 MHz: the BC avalanche current follows the
    // two-pole delay, just as the collector-emitter transport does.
    let expected = [
        Complex64::new(-0.001774651889771782, 0.0012868112960925493),
        Complex64::new(9.590581606050419e-5, -9.066589478545957e-5),
    ];
    for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
        let netlist = parse(&format!(
            "Delayed VBIC avalanche\nVc c 0 {}\nVb b 0 DC {} AC 1\nQ1 c b 0 vm SW_ET=0\n\
             .model vm {kind}(LEVEL=11 IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 AVC1=0.05 AVC2=0.3 TD=1n GMIN=1u TNOM=27)\n.temp 27\n.end\n",
            polarity * 1.8,
            polarity * 0.7,
        ));
        let point = Engine::default()
            .run_ac(&netlist, &[1e8])
            .unwrap()
            .pop()
            .unwrap();
        for (branch, expected) in ["vc", "vb"].into_iter().zip(expected) {
            let actual = branch_current(&point, branch);
            assert!(
                (actual - expected).norm() < 2e-7 * expected.norm(),
                "{kind} {branch}: {actual:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn vbic_zero_parasitic_resistance_preserves_its_junction_admittance() {
    // Older VBIC collapses RBP=0. VBIC 1.3 retains RBX, RBP, and RCX
    // at 1mOhm each in series with the BEP diode and charge.
    let vt = 1.380_662e-23 * 300.15 / 1.602_189e-19;
    let conductance = 1e-15 * (0.2_f64 / vt).exp() / vt;
    let capacitance = 1e-8 / (1.0_f64 - 0.2 / 0.75).powf(0.33);
    let expected = Complex64::new(conductance, std::f64::consts::TAU * 1e3 * capacitance);
    let generated = cfg!(all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t"
    ));
    let levels: &[i32] = if generated { &[4, 11, 12] } else { &[4] };
    for &level in levels {
        let expected = if level >= 11 {
            expected / (1.0 + 3e-3 * expected)
        } else {
            expected
        };
        for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
            let substrate = if level == 11 { "" } else { " 0" };
            let point = solve_one(&format!(
                "Collapsed VBIC parasitic junction\nVc c 0 {}\nVb b 0 DC {} AC 1\nQ1 c b 0{substrate} vm\n\
                 .model vm {kind}(LEVEL={level} IS=1e-40 IBEI=0 IBCI=0 ISP=0 IBEIP=1e-15 CJEP=10n PC=0.75 MC=0.33 RCX=0 RCI=0 RBX=0 RBI=0 RE=0 RBP=0 RS=0 GMIN=0 TNOM=27)\n.temp 27\n.options gmin=0\n.end\n",
                polarity * -0.1,
                polarity * 0.1,
            ));
            let base = branch_current(&point, "vb");
            let collector = branch_current(&point, "vc");
            assert!(
                (base + expected).norm() < 1e-8 * expected.norm(),
                "{level} {kind}: {base:?} != {:?}",
                -expected
            );
            assert!((collector - expected).norm() < 1e-8 * expected.norm());
            assert_eq!(
                point
                    .node_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case("Q1.__bp.internal")),
                level >= 11,
            );
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_extrinsic_avalanche_thermal_derivative_matches_xyce710() {
    for (level, kind, expected) in [
        (11, "NPN", [-1.108942174568846e-5, 3.050645763975771e-7]),
        (11, "PNP", [1.0242380896211347e-5, 4.874652997592307e-7]),
        (12, "NPN", [-1.1089201183715468e-5, 3.048295550222748e-7]),
        (12, "PNP", [1.0242370251186067e-5, 4.872579221019698e-7]),
    ] {
        let polarity = if kind == "PNP" { -1.0 } else { 1.0 };
        let substrate = if level == 12 { " 0" } else { "" };
        let point = solve_one(&format!(
            "VBIC13 avalanche thermal AC\nVc c 0 {}\nVb b 0 {}\nVth th 0 DC 20 AC 1\nQ1 c b 0{substrate} th vm SW_ET=0\n\
             .model vm {kind}(LEVEL={level} IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 AVCX1=0.05 AVCX2=0.3 TAVCX=0.01 RTH=1000 GMIN=1e-6 TNOM=27)\n.temp 27\n.end\n",
            polarity * 1.8,
            polarity * 0.7,
        ));
        for (branch, expected) in ["vc", "vb"].into_iter().zip(expected) {
            let actual = branch_current(&point, branch);
            assert!(
                (actual.re - expected).abs() < 2e-7 * expected.abs(),
                "{level} {kind} {branch}: {actual:?} != {expected:e}"
            );
            assert_eq!(actual.im, 0.0);
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_maxexp_controls_forward_diffusion_capacitance() {
    // With constant base charge and VTF=0, Qbe = TF*(1+2*expLin(0))*If/qb.
    // Include the 1mOhm emitter and two base resistance floors in the
    // operating bias and small-signal degeneration.
    let vt = 1.380_662e-23 * 300.15 / 1.602_189e-19;
    let qb = 0.5 * (((1.0_f64 - 1e-4).powi(2) + 1e-8).sqrt() + 1.0 - 1e-4) + 1e-4;
    let mut vbe = 0.7_f64;
    for _ in 0..4 {
        vbe = 0.7 - 1e-3 * 1e-16 * (vbe / vt).exp() / qb;
    }
    let gm = 1e-16 * (vbe / vt).exp() / (vt * qb);
    let tf = 1e-9 * (1.0 + 2.0 * 0.1 * (1.0 - 0.1_f64.ln()));
    let yq = Complex64::new(0.0, std::f64::consts::TAU * 1e3 * gm * tf);
    let expected = -yq / (1.0 + 1e-3 * gm + 1e-3 * (2.0 + 1.0 / qb) * yq);
    for level in [11, 12] {
        for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
            let substrate = if level == 12 { " 0" } else { "" };
            let point = solve_one(&format!(
                "VBIC13 limited diffusion charge\nVc c 0 {}\nVb b 0 DC {} AC 1\nQ1 c b 0{substrate} vm SW_ET=0\n\
                 .model vm {kind}(LEVEL={level} IS=1e-16 IBEI=0 IBCI=0 ISP=0 RCX=0 RCI=0 RBX=0 RBI=0 RE=0 RBP=0 RS=0 GMIN=0 TF=1n XTF=2 MAXEXP=0.1 TNOM=27)\n.temp 27\n.end\n",
                polarity * 1.8,
                polarity * 0.7,
            ));
            assert!((branch_current(&point, "vb").im - expected.im).abs() < 1e-8 * expected.norm());
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_thermal_port_matches_temperature_dependent_rc_admittance() {
    // SW_ET=0 isolates the thermal R/C port. Its AC conductance is
    // d[theta/R(T)]/dtheta, not simply 1/R(T), and CTH has no hidden floor.
    for level in [11, 12] {
        let substrate = if level == 12 { " 0" } else { "" };
        for (rise, coefficient, effective_c, slope) in [
            (20.0, 0.005, 47.0, 1.0),
            (74.0, 0.005, 100.0 - (-2.0_f64).exp(), (-2.0_f64).exp()),
            (-78.0, 0.005, -50.0 + (-2.0_f64).exp(), (-2.0_f64).exp()),
            (20.0, -0.1, 47.0, 1.0),
        ] {
            for capacitance in [0.0, 1e-15, 2e-6] {
                let point = solve_one(&format!(
                    "VBIC13 thermal small-signal port\nVth th 0 DC {rise} AC 1\n\
                     Q1 0 0 0{substrate} th vm SW_ET=0 M=3\n\
                     .model vm NPN(LEVEL={level} RTH=1000 TCRTH={coefficient} CTH={capacitance} TMINCLIP=-50 TMAXCLIP=100 TNOM=27)\n.temp 27\n.end\n"
                ));
                let resistance = 1000.0 * (1.0 + coefficient * (effective_c - 27.0));
                let conductance = if resistance <= 1e-3 {
                    3e3
                } else {
                    3.0 / resistance
                        - rise * 3.0 * 1000.0 * coefficient * slope / resistance.powi(2)
                };
                let expected = -Complex64::new(
                    conductance,
                    2.0 * std::f64::consts::PI * 1e3 * capacitance * 3.0,
                );
                let actual = branch_current(&point, "Vth");
                assert!(
                    (actual - expected).norm() < 1e-10 * expected.norm().max(1e-6),
                    "LEVEL={level} rise={rise} TCRTH={coefficient} CTH={capacitance}: {actual:?} vs {expected:?}"
                );
            }
        }
    }
}

#[test]
fn one_ampere_through_one_hundred_teraohms_produces_one_hundred_teravolts() {
    let point = solve_one(
        "one-ampere weak-conductance transimpedance\n\
         I1 0 out DC 0 AC 1\n\
         R1 out 0 1e14\n\
         .AC LIN 1 1k 1k\n\
         .END\n",
    );
    let actual = voltage(&point, "out");
    let expected = Complex64::new(1.0e14, 0.0);
    let tolerance = 64.0 * f64::EPSILON * expected.norm();

    assert!(
        (actual - expected).norm() <= tolerance,
        "1 A through 1e14 ohm must produce 1e14 V, got {actual:?} (tolerance {tolerance:.3e})"
    );
}

#[test]
fn exact_and_near_zero_resistors_preserve_their_branch_constitutive_equation() {
    for resistance in ["0", "1e-101"] {
        let point = solve_one(&format!(
            "branch-form short AC constitutive equation\n\
             V1 a 0 DC 0 AC 1e14\n\
             RSHORT a b {resistance}\n\
             RLOAD b 0 1\n\
             .AC LIN 1 1k 1k\n\
             .END\n"
        ));
        let va = voltage(&point, "a");
        let vb = voltage(&point, "b");
        let current = branch_current(&point, "RSHORT");
        let resistance = resistance.parse::<f64>().unwrap();
        let constitutive_residual = va - vb - resistance * current;
        let voltage_tolerance = 2.0 * f64::EPSILON * va.norm().max(vb.norm()).max(1.0);
        let current_tolerance = 64.0 * f64::EPSILON * 1.0e14;

        assert!(
            constitutive_residual.norm() <= voltage_tolerance,
            "RSHORT={resistance:.1e} violates Va-Vb=R*I: Va={va:?}, Vb={vb:?}, I={current:?}, residual={constitutive_residual:?}"
        );
        assert!(
            (current - Complex64::new(1.0e14, 0.0)).norm() <= current_tolerance,
            "RSHORT={resistance:.1e} must carry the one-ohm load current, got {current:?}"
        );
    }
}

/// No element connects left and right to ground, so the source's negative
/// terminal is their reference.
#[test]
fn a_differential_network_nothing_connects_to_ground_is_solved_from_its_negative_node() {
    let point = solve_one(
        "isolated differential AC component\n\
         VREF reference 0 DC 0 AC 0\n\
         RREF reference 0 1k\n\
         VDIFF left right DC 0 AC 1\n\
         RDIFF left right 1k\n\
         .AC LIN 1 1k 1k\n\
         .END\n",
    );
    assert_eq!(voltage(&point, "left"), Complex64::new(1.0, 0.0));
    assert_eq!(voltage(&point, "right"), Complex64::new(0.0, 0.0));
    let current = branch_current(&point, "VDIFF");
    assert!(
        (current - Complex64::new(-1.0e-3, 0.0)).norm() < 1e-15,
        "{current}"
    );
}

#[test]
fn one_ohm_lead_keeps_the_gigaohm_return_in_both_node_orders() {
    for leads in ["R1 out a 1\nR2 a 0 1G", "R2 0 a 1G\nR1 a out 1"] {
        let point = solve_one(&format!("weak return\n{leads}\nI1 0 out AC 1\n.end"));
        assert!((voltage(&point, "out") - 1_000_000_001.).norm() < 1e-3);
        assert!((voltage(&point, "a") - 1_000_000_000.).norm() < 1e-3);
    }
}

#[test]
fn only_a_physical_return_can_carry_a_single_ended_drive() {
    let leads = "R1 out x 1m\nR2 x a 1m\nR3 out y 1m\nR4 y a 1m";
    assert_solver_singular(&format!("floating\nI1 0 out AC 1\n{leads}\n.end"));
    let balanced = solve_one(&format!("balanced\nI1 a out AC 1\n{leads}\n.end"));
    assert!((voltage(&balanced, "out") - voltage(&balanced, "a") - 1e-3).norm() < 1e-15);
    for r in [1e6, 1e15] {
        let grounded = solve_one(&format!("return\nI1 0 out AC 1\n{leads}\nR5 a 0 {r}\n.end"));
        assert!((voltage(&grounded, "out") / (r + 1e-3) - 1.).norm() < 1e-12);
    }
}

#[test]
fn frequency_activated_behavioral_voltage_identity_is_singular() {
    // At DC, HERTZ is zero and BID prescribes V(out)=0, so the bias point is
    // well-defined. At an AC frequency the exact small-signal equation becomes
    // V(out)=V(out), leaving the behavioral branch current underdetermined.
    assert_solver_singular(
        "underdetermined behavioral AC identity\n\
         IEX 0 out DC 0 AC 1\n\
         BID out 0 V={V(out)*(HERTZ>0)}\n\
         RLOAD out 0 1k\n\
         .AC LIN 1 1k 1k\n\
         .END\n",
    );
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn vbic13_pnjmaxi_all_junctions_match_xyce710_dc_and_ac() {
    // Independent Xyce 7.10: different saturation currents in every junction,
    // active IKF/IKR/IKP rolloff, M=3, TRISE and a driven thermal terminal.
    for (level, expected_dc, expected_ac) in [
        (
            11,
            [
                0.0006780911623027872,
                -0.0008715674576252999,
                0.0,
                -0.0590799710590033,
            ],
            [
                Complex64::new(0.0011866741027589229, 0.002958788230962209),
                Complex64::new(-0.0017459812824673904, -0.00296024496477361),
                Complex64::new(0.0, 0.0),
                Complex64::new(-0.00032629244303326096, -0.0018838180623807796),
            ],
        ),
        (
            12,
            [
                0.0010942286843618383,
                -0.0008668472207152475,
                -0.0004208624407979479,
                -0.0585801295584971,
            ],
            [
                Complex64::new(0.0012095912965754297, 0.0029581042907695734),
                Complex64::new(-0.0017953891091435636, -0.0029600985063590974),
                Complex64::new(2.65031740606827e-05, 5.37512843421898e-07),
                Complex64::new(-0.0003084636587386225, -0.0018841134824596002),
            ],
        ),
    ] {
        let substrate = if level == 12 { " s" } else { "" };
        for (kind, p) in [("NPN", 1.0), ("PNP", -1.0)] {
            let netlist = parse(&format!(
                "VBIC PNJMAXI all junctions\nVc c 0 {}\nVb b 0 DC {} AC {p}\nVs s 0 {p}\nVth th 0 DC 20 AC 1\nQ1 c b 0{substrate} th vm SW_ET=1 M=3 TRISE=20\n\
                 .model vm {kind}(LEVEL={level} IS=1e-16 NF=1.1 NR=1.2 ISRR=0.7 TNF=0.001 XISR=1.8 DEAR=0.1 IBEI=1e-17 IBEN=1e-12 NEN=1.5 IBCI=2e-17 IBCN=2e-12 NCN=1.5 IBEIP=3e-17 IBENP=3e-12 IBCIP=4e-17 IBCNP=4e-12 NCNP=1.5 ISP=2e-16 WSP=0.4 WBE=0.6 RCX=1 RCI=1 RBX=1 RBI=1 RE=1 RBP=1 RS=1 GMIN=0 TNOM=27 PNJMAXI=1e-6 RTH=1000 CTH=1p TD=1n TF=1n TR=2n IKF=1e-7 IKR=2e-7 IKP=2e-7 NKF=0.4)\n.temp 27\n.options gmin=0\n.end\n",
                -0.2 * p,
                0.9 * p,
            ));
            let engine = Engine::default();
            let dc = engine.run_dc_op(&netlist).unwrap();
            let ac = engine.run_ac(&netlist, &[1e8]).unwrap().pop().unwrap();
            for (i, (branch, sign)) in [("Vc", p), ("Vb", p), ("Vs", p), ("Vth", 1.0)]
                .into_iter()
                .enumerate()
            {
                let current = dc.branch_current_named(branch).unwrap();
                assert!(
                    (current - sign * expected_dc[i]).abs() < 2e-6 * expected_dc[i].abs() + 1e-14,
                    "LEVEL={level} {kind} DC {branch}: {current}"
                );
                let current = branch_current(&ac, branch);
                assert!(
                    (current - sign * expected_ac[i]).norm() < 2e-6 * expected_ac[i].norm() + 1e-14,
                    "LEVEL={level} {kind} AC {branch}: {current}"
                );
            }
        }
    }
}
