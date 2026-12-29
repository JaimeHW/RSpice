//! Independent physical checks of linear device and source derivatives.
use rspice_core::engine::SensitivityCardResult;
use rspice_core::resource::ResourceKind;
use rspice_core::{ComplexValue, Engine, Netlist, NoAbort, SimulationConfig, SimulationError};

fn run(body: &str, probe: &str, filters: &str, sweep: &str) -> SensitivityCardResult {
    run_with_config(body, probe, filters, sweep, SimulationConfig::default())
}

fn run_with_config(
    body: &str,
    probe: &str,
    filters: &str,
    sweep: &str,
    mut config: SimulationConfig,
) -> SensitivityCardResult {
    let netlist = Netlist::parse(&format!("{body}.sens {probe} {filters}{sweep}\n.end\n")).unwrap();
    let card = netlist
        .analyses
        .iter()
        .find(|card| {
            matches!(
                card,
                rspice_core::netlist::AnalysisCommand::Sensitivity { .. }
            )
        })
        .unwrap();
    // Closed forms describe the authored circuit with no conditioning shunts.
    config.convergence_config.gmin_target = 0.0;
    config.convergence_config.junction_gmin_target = 0.0;
    Engine::try_new(config)
        .unwrap()
        .run_sensitivity_from_card_with_abort(&netlist, card, &NoAbort)
        .unwrap()
}

fn close(actual: ComplexValue, expected: ComplexValue) {
    if expected == ComplexValue::ZERO {
        assert_eq!(actual, expected);
    } else {
        assert!(
            ((actual - expected) / expected).norm() < 2e-9,
            "{actual} != {expected}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn cccs_parameter_differentiates_both_factors_of_the_folded_gain() {
    for (field, slope) in [
        ("2 M={p}", 2.),
        ("{p} M=3 M={-2*p}", -12.),
        ("2 M={p} M=3", 0.),
    ] {
        // VX supplies one ampere in each copy. The last M on F1 wins.
        let cell = format!("VX x 0 1 AC 1 90\nRX x 0 1\nF1 out 0 VX {field}\n");
        for (source, copies) in [
            (cell.clone(), 1.),
            (
                format!("X1 out cell p={{p}} M=3\n.subckt cell out p=10\n{cell}.ends\n"),
                3.,
            ),
        ] {
            let body = format!("CCCS gain\n.param p=3\nR1 out 0 1\n{source}");
            let SensitivityCardResult::Dc(dc) = run(&body, "V(out)", "PARAM:p", "") else {
                unreachable!()
            };
            let SensitivityCardResult::Ac(ac) = run(&body, "V(out)", "PARAM:p", " AC LIN 1 1 1")
            else {
                unreachable!()
            };
            close(
                dc.get("PARAM:P").unwrap().absolute.into(),
                (slope * copies).into(),
            );
            close(
                ac.get("PARAM:P").unwrap().absolute[0],
                ComplexValue::new(0., slope * copies),
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn vccs_gain_and_flattened_multiplicity_have_distinct_directions() {
    for m in [-2., 0., 2.] {
        let body = format!(
            "VCCS multiplicity\nX1 out cell M=3\nR1 out 0 1\n.subckt cell out\n\
             VX x 0 1 AC 1 90\nG1 out 0 x 0 -.003 M={m}\n.ends\n"
        );
        let SensitivityCardResult::Dc(dc) = run(&body, "V(out)", "X1.G1:M", "") else {
            unreachable!()
        };
        close(dc.get("X1.G1_M").unwrap().absolute.into(), 0.003.into());
        let SensitivityCardResult::Ac(ac) =
            run(&body, "V(out)", "X1.G1:GM X1.G1_M", " AC LIN 1 1 1")
        else {
            unreachable!()
        };
        let copies = ac.get("X1.G1_M").unwrap();
        assert_eq!(copies.nominal_value, 3. * m);
        close(copies.absolute[0], ComplexValue::new(0., 0.003));
        close(
            ac.get("X1.G1").unwrap().absolute[0],
            ComplexValue::new(0., -3. * m),
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn literal_controlled_gains_resolve_small_signals_on_a_common_rail() {
    // I(VX) = -1. E2 reads the controlled voltage, or H2 reads the
    // opposing current in V1. V(s) is independent of the gain.
    for (source, field, slope) in [
        ("E1 d s x 0 .003\nE2 out s d s 1e-9", "E1", 1e-9),
        ("H1 d s VX .003\nE2 out s d s 1e-9", "H1", -1e-9),
        (
            "F1 d s VX .003\nV1 d s .1 AC .1\nH2 out s V1 1e-9",
            "F1",
            1e-9,
        ),
        (
            "G1 d s x 0 .003 M=-2\nV1 d s .1 AC .1\nH2 out s V1 1e-9",
            "G1",
            2e-9,
        ),
    ] {
        let body = format!(
            "Controlled drop\n{source}\nR2 s 0 1e9\nI2 0 s 1e-9 AC 1e-9\nVX x 0 1 AC 1\nRX x 0 1\n"
        );
        let SensitivityCardResult::Dc(dc) = run(&body, "V(out)", field, "") else {
            unreachable!()
        };
        let SensitivityCardResult::Ac(ac) = run(&body, "V(out)", field, " AC LIN 1 1 1") else {
            unreachable!()
        };
        close(dc.get(field).unwrap().absolute.into(), slope.into());
        close(ac.get(field).unwrap().absolute[0], slope.into());
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn dc_sensitivity_reads_the_bias_and_each_tangents_own_drive() {
    for (control, gain) in [
        ("E1 c d x 0 1", 1.),
        ("B1 c d V={V(x)*V(x)}", 2.),
        ("H1 c d Vs 1\nVs x y 0\nRy y 0 1", 1.),
    ] {
        let body =
            format!("Controlled differential\nV1 x 0 1\nE2 d 0 x 0 1e18\n{control}\nR1 c d 1\n");
        let SensitivityCardResult::Dc(dc) = run(&body, "V(d,c)", "V1", "") else {
            unreachable!()
        };
        assert!((dc.output_value + 1.).abs() < 1e-9, "{control}");
        assert!(
            (dc.get("V1").unwrap().absolute + gain).abs() < 1e-9,
            "{control}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn resistor_and_capacitor_directions_use_their_solved_differential_voltage() {
    let phase = -47_f64.to_radians();
    let drive = ComplexValue::new(phase.cos(), phase.sin());
    for (source, probe, common) in [
        ("V1 c d 1 AC 1 -47", "I(V1)", "1"),
        ("V1 c d 1 AC 1 -47", "I(V1)", "1e18"),
        ("V1 x 0 1 AC 1 -47\nE1 c d x 0 1", "I(E1)", "1e18"),
    ] {
        let body = format!(
            "Plate directions\n.param rr=1 cc=1p\n{source}\nV2 d 0 {common} AC {common} -47\n\
             R1 c d {{rr}}\nC1 c d {{cc}}\n"
        );
        let SensitivityCardResult::Dc(dc) = run(&body, probe, "R1 PARAM:RR", "") else {
            unreachable!()
        };
        let SensitivityCardResult::Ac(ac) =
            run(&body, probe, "R1 C1 PARAM:RR PARAM:CC", " AC LIN 1 1 1")
        else {
            unreachable!()
        };
        for key in ["R1", "PARAM:RR"] {
            assert!((dc.get(key).unwrap().absolute - 1.).abs() < 1e-9);
            close(ac.get(key).unwrap().absolute[0], drive);
        }
        for key in ["C1", "PARAM:CC"] {
            close(
                ac.get(key).unwrap().absolute[0],
                drive * ComplexValue::new(0., -std::f64::consts::TAU),
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ac_source_fields_keep_their_direction_beside_a_dominant_drive() {
    for (source, name, magnitude) in [
        ("V1 a 0 0 AC 1 30\nR1 a out 1", "V1", 1f64),
        ("I1 0 out 0 AC 1 30 M=2\nR1 0 out 1", "I1", 2.),
    ] {
        let body = format!("Mixed drives\n{source}\nV2 b 0 0 AC 1e15 45\nR2 b out 1\n");
        let mut config = SimulationConfig::default();
        config.resource_limits.max_batch_runs = 2;
        let SensitivityCardResult::Ac(ac) = run_with_config(
            &body,
            "V(out)",
            &format!("{name}_AC_MAG {name}_AC_PHASE"),
            " AC LIN 1 1 1",
            config,
        ) else {
            unreachable!()
        };
        let slope = ComplexValue::new(3f64.sqrt() / 4., 0.25);
        let mag = ac.get(&format!("{name}_AC_MAG")).unwrap();
        assert_eq!(mag.nominal_value, magnitude);
        close(mag.absolute[0], slope);
        close(
            ac.get(&format!("{name}_AC_PHASE")).unwrap().absolute[0],
            slope * ComplexValue::new(0., magnitude.to_radians()),
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ac_differential_nominal_keeps_source_drive_and_branch_drop() {
    let body = "Bridge\n.param amp=2\nI1 a b 0 AC {amp}\nR1 a b 1\nR2 a out 1e18\nR3 b ref 1e18\n\
                VB out mid 0 AC 3e-19\nR4 mid ref 1\nR5 a 0 1e18\nR6 out 0 1e18\n";
    for (field, vector, expected) in [
        ("I1_AC_MAG", "I1_AC_MAG", -6e-19),
        ("PARAM:AMP", "PARAM:AMP", -6e-19),
        ("I1:DC", "I1", 0.),
        ("VB:DC", "VB", 0.),
    ] {
        let mut config = SimulationConfig::default();
        // Nominal sweep and a single adjoint on the measured branch.
        config.resource_limits.max_batch_runs = 2;
        let SensitivityCardResult::Ac(ac) =
            run_with_config(body, "V(out,ref)", field, " AC LIN 1 1 1", config)
        else {
            unreachable!()
        };
        // The one-ohm output arm carries −6e−19 A per ampere.
        close(ac.output_values[0], (-9e-19).into());
        close(ac.get(vector).unwrap().absolute[0], expected.into());
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ac_replay_keeps_the_differential_probe_for_nominal_and_trials() {
    // The diode behind a buffer requires a fresh bias at every trial.
    // The observation arm still carries −6e−19 A per ampere of drive.
    let diode = "I1 a b 0 AC {amp}\nE1 x 0 c d 1\nD1 x 0 die\n.model die D(is=1e-14)";
    for (source, field, vector, slope) in [
        ("V1 x 0 0 AC 2\nG1 a b x 0 1", "G1:GM", "G1", -1.2e-18),
        (diode, "I1_AC_MAG", "I1_AC_MAG", -6e-19),
        (diode, "PARAM:AMP", "PARAM:AMP", -6e-19),
    ] {
        let body = format!(
            "Bridge\n.param amp=2\n{source}\nR1 a b 1\nR2 a c 1e18\nR3 b d 1e18\n\
             R4 c d 1\nR5 a 0 1e18\nR6 c 0 1e18\n"
        );
        let SensitivityCardResult::Ac(ac) = run(&body, "V(c,d)", field, " AC LIN 2 1 4") else {
            unreachable!()
        };
        for i in 0..2 {
            close(ac.output_values[i], (-1.2e-18).into());
            close(ac.get(vector).unwrap().absolute[i], slope.into());
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ac_bias_replay_keeps_one_resistor_layout_across_sources() {
    // Each current drive changes a bridge resistor from nodal to branch
    // form as soon as its DC bias leaves zero. TC selects the replay path.
    let r = 1000. * 3300. / 6500.;
    for bias in [0., 1e-3] {
        let body = format!(
            "Bridge pair\nI1 a b {bias} AC 1\nI2 c d 0 AC 1 M=2\n\
             R1 a b 3300\nR2 a 0 1000 TC=0\nR3 b 0 2200\n\
             R4 c d 3300\nR5 c 0 1000\nR6 d 0 2200\n"
        );
        let SensitivityCardResult::Ac(ac) = run(
            &body,
            "V(a,c)",
            "I1:DC I2:DC I1_AC_MAG I2_AC_MAG",
            " AC LIN 2 1 1000",
        ) else {
            unreachable!()
        };
        for i in 0..2 {
            close(ac.output_values[i], r.into());
            for (field, slope) in [("I1", 0.), ("I2", 0.), ("I1_AC_MAG", -r), ("I2_AC_MAG", r)] {
                close(ac.get(field).unwrap().absolute[i], slope.into());
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ac_bias_replay_retains_the_nonlinear_response_at_zero_bias() {
    // At zero diode bias R = 1/(1 mS + g), dg/dv = g/Vt. The DC
    // voltage changes by R per ampere and by R/1000 per volt.
    let body = "Diode bias\nV1 b 0 0\nR1 b out 1k\nI1 0 out 0 AC 1\n\
                D1 out 0 dm\n.model dm d(is=1e-5 n=1)\n";
    let SensitivityCardResult::Ac(ac) = run(body, "V(out)", "I1:DC V1:DC", " AC LIN 1 1 1") else {
        unreachable!()
    };
    let vt = rspice_core::constants::thermal_voltage(300.15);
    let g = 1e-5 / vt;
    let r = (0.001 + g).recip();
    let slope = -g * r.powi(3) / vt;
    for (field, value) in [("I1", slope), ("V1", slope * 0.001)] {
        let actual = ac.get(field).unwrap().absolute[0];
        assert!(
            (actual / value - 1.).norm() < 1e-6,
            "{field}: {actual} vs {value}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ac_differential_adjoint_retry_charges_one_sweep_for_active_loading() {
    // At the port G1 looks weak, but E1 makes it a 1e10 S load.
    // Restoring the branch feedthrough would subtract nearly equal terms.
    let deck = Netlist::parse(
        "Active port\nI1 a b 0 AC 1\nR1 a b 1\nR2 a 0 1e10\nR3 b 0 1e10\n\
         E1 x 0 a b 1e19\nG1 a b x 0 1e-9\n.sens V(a,b) I1_AC_MAG AC LIN 2 1 4\n.end\n",
    )
    .unwrap();
    let run = |budget| {
        let mut config = SimulationConfig::default();
        config.resource_limits.max_batch_runs = budget;
        Engine::try_new(config)
            .unwrap()
            .run_sensitivity_from_card_with_abort(&deck, &deck.analyses[0], &NoAbort)
    };
    assert!(matches!(run(2), Err(SimulationError::ResourceLimit(limit))
        if limit.resource == ResourceKind::BatchRuns && limit.requested == 3));
    let SensitivityCardResult::Ac(ac) = run(3).unwrap() else {
        unreachable!()
    };
    for &slope in &ac.get("I1_AC_MAG").unwrap().absolute {
        close(slope, (-1. / (1. + 1e10)).into());
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn differential_current_source_reuses_one_solve_for_magnitude_and_phase() {
    let adjacent = "R1 a b 1m";
    let split = "R1 a y .5m\nR4 y b .5m";
    // The branch receives a fraction 1m / (2e15 + 1m) of the drive.
    let slope = ComplexValue::new(3f64.sqrt(), 1.) * 2.5e-19;
    // Device fields share one unit solve. Each parameter has its own
    // adjoint and can recover the drop from R1's column only when R1 spans
    // both terminals. The split path needs a unit solve per parameter.
    for (link, magnitude, phase, runs) in [
        (adjacent, "I1_AC_MAG", "I1_AC_PHASE", 3),
        (adjacent, "PARAM:AMP", "PARAM:PHI", 3),
        (split, "I1_AC_MAG", "I1_AC_PHASE", 3),
        (split, "PARAM:AMP", "PARAM:PHI", 5),
    ] {
        let deck = Netlist::parse(&format!(
            "Weak transfer\n.param amp=2 phi=30\nI1 a b 0 AC {{amp}} {{phi}}\n\
             {link}\nR2 a 0 1e15\nR3 b x 1e15\nVS x 0 0\n\
             .sens I(VS) {magnitude} {phase} AC LIN 2 1 4\n.end\n"
        ))
        .unwrap();
        let run = |budget| {
            let mut config = SimulationConfig::default();
            config.resource_limits.max_batch_runs = budget;
            Engine::try_new(config)
                .unwrap()
                .run_sensitivity_from_card_with_abort(&deck, &deck.analyses[0], &NoAbort)
        };
        assert!(
            matches!(run(runs - 1), Err(SimulationError::ResourceLimit(limit))
            if limit.resource == ResourceKind::BatchRuns && limit.requested == runs)
        );
        let SensitivityCardResult::Ac(ac) = run(runs).unwrap() else {
            unreachable!()
        };
        for i in 0..2 {
            close(ac.get(magnitude).unwrap().absolute[i], slope);
            close(
                ac.get(phase).unwrap().absolute[i],
                slope * ComplexValue::new(0., 2f64.to_radians()),
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn passive_sensitivity_preserves_scale_before_the_copy_count() {
    // A matched divider and two low-pass filters at their corner. The
    // intermediate raw * scale overflows, underflows or is subnormal.
    for (raw, scale, m, effective) in [
        (1e155, 1e155, 1e300, 1e10),
        (1e-160, 1e-170, 1e-300, 1e-30),
        (1e-160, 1e-160, 1e-300, 1e-20),
    ] {
        let frequency = 1. / (std::f64::consts::TAU * effective);
        for (part, load, copies, slope) in [
            ("R1 a out", format!("R2 out 0 {effective:e}"), m, -0.25),
            ("L1 a out", "R2 out 0 1".into(), m, -0.5),
            ("C1 out 0", "R2 a out 1".into(), 1. / m, -0.5),
        ] {
            let body = format!(
                "Scaled passive\n.param raw={raw:e} ss={scale:e} mm={copies:e}\nV1 a 0 1 AC 1\n\
                 {part} {{raw}} SCALE={{ss}} M={{mm}}\n{load}\n"
            );
            let sweep = format!(" AC LIN 1 {frequency:e} {frequency:e}");
            let SensitivityCardResult::Ac(result) = run(&body, "V(out)", "PARAM:*", &sweep) else {
                unreachable!()
            };
            let capacitive = part.starts_with('C');
            close(
                result.output_values[0],
                ComplexValue::new(0.5, if slope == -0.25 { 0. } else { -0.5 }),
            );
            for (key, value, expected) in [
                ("PARAM:RAW", raw, slope),
                ("PARAM:SS", scale, slope),
                ("PARAM:MM", copies, if capacitive { slope } else { -slope }),
            ] {
                close(
                    result.get(key).unwrap().absolute[0] * value,
                    expected.into(),
                );
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn reactive_scale_sensitivity_retains_small_phase_rotations() {
    // Both phasor components are large compared with the perturbation.
    // Each filter has H = 1 / (1 + x), x = jwRC or jwL/R.
    let input = ComplexValue::from_polar(1., std::f64::consts::FRAC_PI_4);
    for (id, parts, factor, sign, current) in [
        ("C1", "R1 in out 10m\nC1 out 0", 0.01 * 3. * 2., 1., 100.),
        ("L1", "R1 out 0 1k\nL1 in out", 3. / 2. / 1e3, -1., -1e-3),
    ] {
        let body = format!("Scaled filter\n.temp 85\nV1 in 0 1 AC 1 45\n{parts} 1f SCALE=3 M=2\n");
        let x = ComplexValue::new(0., std::f64::consts::TAU * 1e3 * 1e-15 * factor);
        let slope = -input * x / (x + 1.).powi(2);
        for (probe, scale) in [("V(out)", 1.), ("I(V1)", current)] {
            let SensitivityCardResult::Ac(r) = run(&body, probe, id, " AC LIN 1 1k 1k") else {
                unreachable!()
            };
            let d = |field: &str| r.get(&format!("{id}{field}")).unwrap().absolute[0];
            close(d("") * 1e-15, slope * scale);
            close(d("_SCALE") * 3., slope * scale);
            close(d("_M") * 2., slope * scale * sign);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn capacitor_copy_sensitivity_includes_all_four_parasitics() {
    let body = "Copied network\nV1 in 0 1 AC 1\nR1 in out 1k\n.subckt cell x\n\
        C1 x 0 1u Lser=1m Rser=100 Rpar=1k Cpar=1u M=2\n.ends\nX1 out cell M=3\n";
    let SensitivityCardResult::Ac(r) =
        run(body, "V(out)", "X1.C1_M X1.LC1#SER_M", " AC LIN 1 1k 1k")
    else {
        unreachable!()
    };
    // H = 1 / (1 + M R Y) for the entire parallel load, M = 2 * 3.
    let h = r.output_values[0];
    close(r.get("X1.C1_M").unwrap().absolute[0] * 6., h * (h - 1.));
    close(
        r.get("X1.LC1#SER_M").unwrap().absolute[0],
        ComplexValue::ZERO,
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn shunt_sensitivity_uses_the_resolved_drop_in_both_solves() {
    // At 1 kHz the parallel impedance per copy is (1-j)*0.5 mΩ.
    // The actual voltage drop is less than one ulp at the input.
    let z = ComplexValue::new(0.5e-3, -0.5e-3);
    let h = 1. / (1. + z / 6e12);
    let dc = h * h * z * z * ComplexValue::new(0., std::f64::consts::TAU * 1e3) / 6e12;
    let dm = h * h * z / 36e12;
    for (probe, scale) in [("V(out)", 1.), ("I(V1)", -1e-12), ("I(R1)", 1e-12)] {
        let SensitivityCardResult::Ac(result) = run(
            "Parallel shunt\nV1 a 0 1 AC 1\nR1 a out 1m M=6 Cpar=0.15915494309189535\nR2 out 0 1e12\n",
            probe,
            "CR1#PAR R1_M",
            " AC LIN 1 1k 1k",
        ) else {
            unreachable!()
        };
        close(result.get("CR1#PAR").unwrap().absolute[0], dc * scale);
        close(result.get("R1_M").unwrap().absolute[0], dm * scale);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn shunt_sensitivity_includes_only_the_physical_branch_controls() {
    let body = "Controlled shunt\nV1 a 0 1 AC 1\nR1 a out 1m M=6 Cpar=0.15915494309189535\nR2 out 0 1e12\n\
        F1 y 0 R1 2\nR3 y 0 1k\nH1 z 0 R1 2k\n";
    // At 1 kHz the intrinsic current is Iload/(1+j), while the lead
    // current equals Iload. V(y,z) = -4000 times the controlling current.
    let sweep = " AC LIN 1 1k 1k";
    let xyce = SimulationConfig {
        spice_dialect: rspice_core::SpiceDialect::Xyce,
        ..SimulationConfig::default()
    };
    let SensitivityCardResult::Ac(result) = run_with_config(body, "V(y,z)", "CR1#PAR", sweep, xyce)
    else {
        unreachable!()
    };
    close(result.output_values[0], ComplexValue::new(-2e-9, 2e-9));
    close(
        result.get("CR1#PAR").unwrap().absolute[0],
        (std::f64::consts::TAU * 2e-9).into(),
    );
    // Native control sources observe the lead meter, leaving the
    // physical branch column untouched.
    let SensitivityCardResult::Ac(result) = run(body, "V(y,z)", "CR1#PAR", sweep) else {
        unreachable!()
    };
    close(result.output_values[0], (-4e-9).into());
    close(
        result.get("CR1#PAR").unwrap().absolute[0],
        (-std::f64::consts::TAU * 1e-24 / 3.).into(),
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn shunted_resistor_differentiates_the_intrinsic_current_not_the_meter() {
    // Vout = (1/R + 1/Rpar) / (1/R + 1/Rpar + 1/Rload).
    // The public current includes Rpar, but only R changes.
    let body = "Shunted divider\nV1 in 0 DC 1 AC 1\nR1 in out 1k Rpar=1k\nR2 out 0 1k\n";
    for (probe, scale) in [("V(out)", 1.), ("I(V1)", -0.001), ("I(R1)", 0.001)] {
        let slope = (-scale / 9000.).into();
        for sweep in ["", " AC LIN 2 1 1000"] {
            match run(body, probe, "R1", sweep) {
                SensitivityCardResult::Dc(result) => {
                    close(result.get("R1").unwrap().absolute.into(), slope);
                }
                SensitivityCardResult::Ac(result) => {
                    for &derivative in &result.get("R1").unwrap().absolute {
                        close(derivative, slope);
                    }
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_reference_resistor_has_zero_differential_sensitivity() {
    let body = "Floating divider\nV1 20 10 DC 1 AC 1\nR0 10 0 1k\nR1 20 30 1k\nR2 30 10 1k\n";
    for sweep in ["", " AC LIN 2 1 1000"] {
        match run(body, "V(30,10)", "R0", sweep) {
            SensitivityCardResult::Dc(result) => {
                close(result.output_value.into(), 0.5.into());
                close(
                    result.get("R0").unwrap().absolute.into(),
                    ComplexValue::ZERO,
                );
            }
            SensitivityCardResult::Ac(result) => {
                for (&output, &derivative) in result
                    .output_values
                    .iter()
                    .zip(&result.get("R0").unwrap().absolute)
                {
                    close(output, 0.5.into());
                    close(derivative, ComplexValue::ZERO);
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_small_physical_derivative_is_retained_below_probe_roundoff() {
    // d(Rweak || 1)/dRweak = 1/(Rweak+1)^2, about 1e-20 V/ohm.
    let body = "Weak resistor\nI1 0 out DC 1 AC 1\nRweak out 0 1e10\nRload out 0 1\n";
    let expected = 1.0 / (1e10_f64 + 1.0).powi(2);
    for sweep in ["", " AC LIN 2 1 1000"] {
        match run(body, "V(out)", "Rweak", sweep) {
            SensitivityCardResult::Dc(result) => {
                close(
                    result.get("Rweak").unwrap().absolute.into(),
                    expected.into(),
                );
            }
            SensitivityCardResult::Ac(result) => {
                for &derivative in &result.get("Rweak").unwrap().absolute {
                    close(derivative, expected.into());
                }
            }
        }
    }
}

fn rlc_response(frequency: f64, current: bool) -> (ComplexValue, [ComplexValue; 3]) {
    rlc_response_with(frequency, current, 0.01, 1e-6)
}

fn rlc_response_with(
    frequency: f64,
    current: bool,
    inductance: f64,
    capacitance: f64,
) -> (ComplexValue, [ComplexValue; 3]) {
    let jw = ComplexValue::new(0.0, std::f64::consts::TAU * frequency);
    let series = 100.0 + jw * inductance;
    let load = 1e-6 + jw * capacitance;
    let denominator = 1.0 + series * load;
    if current {
        (
            -load / denominator,
            [
                load * load / denominator.powi(2),
                jw * load * load / denominator.powi(2),
                -jw / denominator.powi(2),
            ],
        )
    } else {
        (
            1.0 / denominator,
            [
                -load / denominator.powi(2),
                -jw * load / denominator.powi(2),
                -jw * series / denominator.powi(2),
            ],
        )
    }
}

/// Negative L and C are valid elements, so a field derivative at a negative
/// nominal is two-sided and follows the same closed form.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn negative_inductance_and_capacitance_keep_their_closed_form_derivatives() {
    let body = "Negative LC derivatives\nV1 in 0 DC 1 AC 1\nR1 in mid 100\nL1 mid out -10m\nC1 out 0 -1u\nRload out 0 1meg\n";
    for frequency in [123.0, 10000.0] {
        let SensitivityCardResult::Ac(ac) = run(
            body,
            "V(out)",
            "R1 L1 C1",
            &format!(" AC LIN 1 {frequency} {frequency}"),
        ) else {
            panic!("expected AC")
        };
        let (value, derivatives) = rlc_response_with(frequency, false, -0.01, -1e-6);
        close(ac.output_values[0], value);
        for (name, expected) in ["R1", "L1", "C1"].into_iter().zip(derivatives) {
            close(ac.get(name).unwrap().absolute[0], expected);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn rlc_voltage_and_branch_current_follow_their_closed_form_derivatives() {
    let body = "RLC derivatives\nV1 in 0 DC 1 AC 1\nR1 in mid 100\nL1 mid out 10m\nC1 out 0 1u\nRload out 0 1meg\n";
    for (probe, current) in [("V(out)", false), ("I(V1)", true)] {
        let SensitivityCardResult::Dc(dc) = run(body, probe, "R1 L1 C1", "") else {
            panic!("expected DC")
        };
        let (value, derivatives) = rlc_response(0.0, current);
        close(dc.output_value.into(), value);
        for (name, expected) in ["R1", "L1", "C1"].into_iter().zip(derivatives) {
            close(dc.get(name).unwrap().absolute.into(), expected);
        }
        for frequency in [0.25, 123.0, 10000.0] {
            let SensitivityCardResult::Ac(ac) = run(
                body,
                probe,
                "R1 L1 C1",
                &format!(" AC LIN 1 {frequency} {frequency}"),
            ) else {
                panic!("expected AC")
            };
            let (value, derivatives) = rlc_response(frequency, current);
            close(ac.output_values[0], value);
            for (name, expected) in ["R1", "L1", "C1"].into_iter().zip(derivatives) {
                close(ac.get(name).unwrap().absolute[0], expected);
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn branch_form_resistance_has_the_same_physical_derivative() {
    // The explicit storage threshold creates the resistor's current unknown:
    // I(R1)=1/R1 and dI(R1)/dR1=-1/R1^2, with its constitutive equation retained.
    let body =
        "Branch resistor\nV1 in 0 DC 1 AC 1\nR1 in 0 1k\n.options device zeroresistancetol=1k\n";
    for sweep in ["", " AC LIN 2 1 1000"] {
        match run(body, "I(R1)", "R1", sweep) {
            SensitivityCardResult::Dc(result) => {
                close(result.output_value.into(), 1e-3.into());
                close(result.get("R1").unwrap().absolute.into(), (-1e-6).into());
            }
            SensitivityCardResult::Ac(result) => {
                for (&output, &derivative) in result
                    .output_values
                    .iter()
                    .zip(&result.get("R1").unwrap().absolute)
                {
                    close(output, 1e-3.into());
                    close(derivative, (-1e-6).into());
                }
            }
        }
    }
}

fn check_thermal_direction(engine: &Engine, deck: &Netlist, nominal: f64, slope: f64) {
    let output = rspice_core::analysis::AcSensitivityOutput::Voltage {
        positive: engine
            .build_circuit(deck)
            .unwrap()
            .get_node_by_name("out")
            .unwrap(),
        negative: None,
    };
    let filters = ["PARAM:p".into()];
    let dc = engine
        .run_sensitivity_dc_complete_with_abort(deck, output.clone(), &filters, &NoAbort)
        .unwrap();
    let ac = engine
        .run_sensitivity_ac_complete(deck, output, &[1.], &filters)
        .unwrap();
    close(dc.output_value.into(), nominal.into());
    close(ac.output_values[0], nominal.into());
    close(dc.get("PARAM:P").unwrap().absolute.into(), slope.into());
    close(ac.get("PARAM:P").unwrap().absolute[0], slope.into());
    let point = engine
        .run_dc_voltage_with_design_tangents_with_abort(
            deck,
            ["out", "0"],
            &[("p".into(), 1.)],
            &NoAbort,
        )
        .unwrap();
    let names = &point.operating_point().node_names;
    let nodes = ["out", "0"].map(|node| {
        names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(node))
            .unwrap()
    });
    let derivative = point
        .into_derivatives(nodes)
        .unwrap()
        .pop()
        .unwrap()
        .unwrap();
    assert!(
        (derivative - slope).abs() <= 2e-8 * slope.abs(),
        "{derivative} != {slope}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn design_residuals_follow_the_trial_temperature_of_device_laws() {
    let deck = Netlist::parse(
        "Hot resistor\n.param p=1\n.options temp={75*p}\nI1 0 out 1m AC 1m\nR1 out 0 1k TC1=.01 TNOM=27\n.end",
    ).unwrap();
    check_thermal_direction(&Engine::default(), &deck, 1.48, 0.75);
    let pinned = Engine::new_with_resolved_config(SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    });
    check_thermal_direction(&pinned, &deck, 1.48, 0.);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_parameterized_temperature_moves_eager_source_values_and_multipliers() {
    for (card, source, slope) in [
        (
            ".options temp={75*p}",
            "V1 out 0 {p*TEMP} AC {p*TEMP}",
            150.,
        ),
        (".temp {75*p}", "V1 out 0 {TEMPER} AC {TEMPER}", 75.),
        (".options tnom={75*p}", "V1 out 0 {TNOM} AC {TNOM}", 75.),
        (
            ".options temp={75*p}",
            "I1 0 out 1m AC 1m\nR1 out 0 1k M={1/TEMP}",
            75.,
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "Thermal direction\n.param p=1\n{card}\n{source}\n.end"
        ))
        .unwrap();
        check_thermal_direction(&Engine::default(), &deck, 75., slope);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_pinned_temperature_removes_only_the_thermal_part_of_a_design_direction() {
    let deck = Netlist::parse(
        "Thermal direction\n.param p=1\n.options temp={75*p}\n.param x={TEMP}\n\
         I1 0 out 1m AC 1m\nR1 out 0 {1k*(p+x)}\n.end",
    )
    .unwrap();
    let pinned = Engine::try_new_for_netlist(
        SimulationConfig::default(),
        &deck,
        rspice_core::SimulationConfigOverrides {
            temperature_kelvin: Some(348.15),
            ..Default::default()
        },
    )
    .unwrap();
    check_thermal_direction(&Engine::default(), &deck, 76., 76.);
    check_thermal_direction(&pinned, &deck, 76., 1.);
    check_thermal_direction(
        &Engine::new_with_resolved_config(pinned.config().clone()),
        &deck,
        76.,
        1.,
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn run_temperature_rebinds_eager_values_before_nominal_and_tangent_solves() {
    let base = SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    };
    for card in ["", ".options temp={40*p}"] {
        let source = format!(
            "Eager thermal readings\n.param p=1\n{card}\n.param x={{TEMP}}\n\
             .if (TEMPER > 50)\nV1 out 0 {{p*x}} AC {{p*x}}\n.else\nV1 out 0 1 AC 1\n.endif\n.end"
        );
        let deck = Netlist::parse(&source).unwrap();
        let engine = if card.is_empty() {
            Engine::new(base.clone())
        } else {
            Engine::new_with_resolved_config(base.clone())
        };
        check_thermal_direction(&engine, &deck, 75., 75.);
        assert_eq!(
            deck.params.get("x"),
            Some(if card.is_empty() { 27. } else { 40. })
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn fixed_ambient_preserves_an_authored_temp_until_a_physical_sweep() {
    let deck = Netlist::parse(
        "Separate temperatures\n.param p=1 TEMP={45*p}\n.temp 40\n\
         V1 out 0 {p*(TEMP+TEMPER)} AC {p*(TEMP+TEMPER)}\nR1 out 0 1k\n.end",
    )
    .unwrap();
    let pinned = Engine::try_new_for_netlist(
        SimulationConfig::default(),
        &deck,
        rspice_core::SimulationConfigOverrides {
            temperature_kelvin: Some(348.15),
            ..Default::default()
        },
    )
    .unwrap();
    check_thermal_direction(&pinned, &deck, 120., 165.);
    let step = |name, value| {
        pinned.run_step(&deck, name, &[value]).unwrap()[0]
            .1
            .try_voltage_named("out")
            .unwrap()
    };
    assert!((step("p", 2.) - 330.).abs() < 1e-10);
    assert!((step("TEMP", 12.) - 24.).abs() < 1e-10);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn temperature_rebind_preserves_seed_and_refuses_to_erase_typed_edits() {
    let source =
        "Seeded source\n.options seed=37\n.param draw={aunif(0,1)}\nV1 out 0 {TEMP+draw}\n.end";
    let mut deck = Netlist::parse(source).unwrap();
    let expected = Netlist::parse(&source.replace(".end", ".temp 75\n.end")).unwrap();
    let engine = Engine::new(SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    });
    let result = engine.run_dc_op(&deck).unwrap();
    let node = result
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("out"))
        .unwrap();
    close(
        result.node_voltages[node].into(),
        (75. + expected.params.get("draw").unwrap()).into(),
    );
    assert_eq!(
        deck.params.random().next_uniform(),
        expected.params.random().next_uniform()
    );
    deck.elements[0].nodes[0] = "edited".into();
    assert!(
        engine
            .run_dc_op(&deck)
            .unwrap_err()
            .to_string()
            .contains("edited")
    );
    assert!(Engine::default().run_dc_op(&deck).is_ok());
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sensitivity_freezes_temperature_expressions_at_the_deck_bias() {
    // The complete APIs also accept a base engine with no deck options applied.
    let engine = Engine::default();
    let filters = ["R1:R".into(), "PARAM:p".into()];
    for (card, variable) in [(".temp 75", "TEMP"), (".options temp=75", "TEMPER")] {
        let deck = Netlist::parse(&format!(
            "Hot divider\n.param p=1\n{card}\nV1 in 0 1 AC 1\nR1 in out {{1k*p*{variable}}}\nR2 out 0 25k\n.end\n"
        )).unwrap();
        let output = rspice_core::analysis::AcSensitivityOutput::Voltage {
            positive: engine
                .build_circuit(&deck)
                .unwrap()
                .get_node_by_name("out")
                .unwrap(),
            negative: None,
        };
        let dc = engine
            .run_sensitivity_dc_complete_with_abort(&deck, output.clone(), &filters, &NoAbort)
            .unwrap();
        let ac = engine
            .run_sensitivity_ac_complete(&deck, output, &[1.], &filters)
            .unwrap();
        let r = dc.get("R1").unwrap();
        close(dc.output_value.into(), 0.25.into());
        close(r.nominal_value.into(), 75e3.into());
        close(r.absolute.into(), (-2.5e-6).into());
        close(dc.get("PARAM:P").unwrap().absolute.into(), (-0.1875).into());
        let r = ac.get("R1").unwrap();
        close(ac.output_values[0], 0.25.into());
        close(r.nominal_value.into(), 75e3.into());
        close(r.absolute[0], (-2.5e-6).into());
        close(ac.get("PARAM:P").unwrap().absolute[0], (-0.1875).into());
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn temperature_dependent_resistors_keep_the_physical_field_scaling() {
    let body = "Temperature derivative\n.temp 127\n.options tnom=27\nV1 in 0 DC 1 AC 1\nR1 in out 1k tc1=0.001\nRload out 0 1k\n";
    let expected = -1.1 * 1000.0 / 2100.0_f64.powi(2);
    for sweep in ["", " AC LIN 1 1 1"] {
        match run(body, "V(out)", "R1:R", sweep) {
            SensitivityCardResult::Dc(result) => {
                close(result.sensitivities[0].absolute.into(), expected.into())
            }
            SensitivityCardResult::Ac(result) => {
                close(result.sensitivities[0].absolute[0], expected.into())
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn analytic_device_solves_consume_the_shared_run_budget() {
    for sweep in ["", " AC LIN 1 1 1"] {
        let netlist = Netlist::parse(&format!(
            "Run admission\nI1 0 out DC 1 AC 1\nR1 out 0 1\n.sens V(out) R1{sweep}\n.end\n"
        ))
        .unwrap();
        let mut config = SimulationConfig::default();
        config.resource_limits.max_batch_runs = 1;
        let error = Engine::try_new(config)
            .unwrap()
            .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
            .unwrap_err();
        assert!(
            matches!(error, SimulationError::ResourceLimit(limit) if limit.resource == ResourceKind::BatchRuns && limit.requested == 2)
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn multiple_passive_selectors_share_one_adjoint_run() {
    for sweep in ["", " AC LIN 3 1 10"] {
        let netlist = Netlist::parse(&format!(
            "Shared adjoint\nI1 0 out DC 1 AC 1\nR1 out 0 3\nR2 out 0 3\nR3 out 0 3\n.sens V(out) R1 R2 R3{sweep}\n.end\n"
        ))
        .unwrap();
        let run = |budget| {
            let mut config = SimulationConfig::default();
            config.resource_limits.max_batch_runs = budget;
            config.convergence_config.gmin_target = 0.0;
            config.convergence_config.junction_gmin_target = 0.0;
            Engine::try_new(config)
                .unwrap()
                .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
        };
        assert!(matches!(
            run(1),
            Err(SimulationError::ResourceLimit(limit))
                if limit.resource == ResourceKind::BatchRuns && limit.requested == 2
        ));
        let result = run(2).unwrap();
        for name in ["R1", "R2", "R3"] {
            match &result {
                SensitivityCardResult::Dc(dc) => {
                    close(dc.get(name).unwrap().absolute.into(), (1.0 / 9.0).into());
                }
                SensitivityCardResult::Ac(ac) => {
                    for &derivative in &ac.get(name).unwrap().absolute {
                        close(derivative, (1.0 / 9.0).into());
                    }
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn terminal_meter_sensitivity_follows_its_materialized_connections() {
    use rspice_core::netlist::TerminalCurrentProbe;
    for sweep in ["", " AC LIN 1 1 1"] {
        let mut netlist = Netlist::parse(&format!("Meter derivative\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nRload out 0 1k\n.sens I(VMETER) R1{sweep}\n.end\n")).unwrap();
        netlist.add_terminal_current_probe(TerminalCurrentProbe {
            device: "R1".into(),
            terminal: 0,
            source_name: "VMETER".into(),
            node_name: "meter_private".into(),
        });
        let result = Engine::default()
            .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
            .unwrap();
        match result {
            SensitivityCardResult::Dc(result) => {
                close(result.get("R1").unwrap().absolute.into(), (-2.5e-7).into())
            }
            SensitivityCardResult::Ac(result) => {
                close(result.get("R1").unwrap().absolute[0], (-2.5e-7).into())
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn reduced_topology_is_not_differentiated_as_an_unreduced_device() {
    for sweep in ["", " AC LIN 1 1 1"] {
        let mut netlist = Netlist::parse(&format!("Reduced derivative\nV1 in 0 DC 1 AC 1\nR1 in out 1e-110\nRload out 0 1k\n.sens I(V1) R1{sweep}\n.end\n")).unwrap();
        netlist.options.topology_supernode = Some(true);
        netlist.options.device_zero_resistance_tol = Some(1e-100);
        let result = Engine::default()
            .run_sensitivity_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
            .unwrap();
        // Every accepted perturbation remains inside the explicitly reduced
        // topology: this field has no remaining equation in that circuit.
        match result {
            SensitivityCardResult::Dc(result) => close(
                result.get("R1").unwrap().absolute.into(),
                ComplexValue::ZERO,
            ),
            SensitivityCardResult::Ac(result) => {
                close(result.get("R1").unwrap().absolute[0], ComplexValue::ZERO)
            }
        }
    }
}
