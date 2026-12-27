//! Build-time policy for MOS model levels without a native implementation.
//!
//! BSIM-class cards without a native port (LEVEL=53, ...) must be rejected
//! with a remediation message instead of silently running the simplified
//! short-channel approximation, which honors only a handful of parameters
//! and produces plausible-looking but wrong currents. Legacy
//! `.options allow_simplified_mos` input must not downgrade that rejection;
//! LEVEL=3 routes natively as Berkeley MOS3; LEVEL=9 routes either
//! to ngspice MOS9 or Xyce BSIM3 by dialect/parameter surface; LEVEL=8/49
//! route to the native BSIM3v3.3 port, LEVEL=14/54 to the native BSIM4 v4.8
//! port, and LEVEL=260 (EKV 2.6, as are 5, 12, 44 and 55 in the Best dialect),
//! LEVEL=301 (EKV3) and the CMC/HiSIM levels
//! run on their generated Verilog-A modules or are refused by name where the
//! build does not carry them.

use rspice_core::circuit::DeviceOpReport;
use rspice_core::config::ClassicMosModel;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

use super::log_capture;

fn op_deck(model_line: &str, options_line: &str) -> String {
    format!(
        "* mos level policy\n\
         vdd d 0 dc 1.8\n\
         vg g 0 dc 1.0\n\
         m1 d g 0 0 nmod w=1u l=0.1u\n\
         {model_line}\n\
         {options_line}\n\
         .op\n\
         .end\n"
    )
}

fn run_report(deck: &str) -> Result<DeviceOpReport, String> {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    engine
        .run_dc_op_with_report(&netlist)
        .map(|(_, report)| report)
        .map_err(|err| err.to_string())
}

fn run(deck: &str) -> Result<(), String> {
    run_report(deck).map(|_| ())
}

/// `config`, under the dialect that reads `level` as the native family these
/// tests check. LEVEL=5 is ngspice's BSIM2 and LEVEL=55 its BSIM3-SOI FD,
/// which the Best dialect runs on EKV 2.6, so those run under the ngspice
/// dialect; every other native level reads the same in the Best dialect.
fn native_config(level: i32, config: SimulationConfig) -> SimulationConfig {
    if matches!(level, 5 | 55) {
        config.with_spice_dialect(rspice_core::engine::SpiceDialect::Ngspice)
    } else {
        config
    }
}

fn native_engine(level: i32) -> Engine {
    Engine::new(native_config(level, SimulationConfig::default()))
}

fn check_native_mos_parallel_equivalence(analysis: &str) {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::numerics::integration::IntegrationMethod;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for level in [1, 2, 3, 4, 5, 6, 9] {
            if level == 9 && dialect == SpiceDialect::Xyce {
                continue;
            }
            let narrow = if matches!(level, 2 | 3 | 9) {
                "DELTA=1"
            } else {
                ""
            };
            for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                for series in ["", "RD=20 RS=10"] {
                    for multiplier in ["M=3", "M=1.5 NF=2"] {
                        for (gate, drain, bulk) in [(-1.0, 0.0, 0.2), (1.5, 1.0, -0.2)] {
                            let context = format!(
                                "{analysis} {dialect:?} L{level} {kind} {series} {multiplier} bias=({gate},{drain},{bulk})"
                            );
                            let deck = |parallel| {
                                let mut text = format!(
                                    "MOS parallel equivalence\nVD d 0 DC {} AC 0.3 PWL(0 {} 1u {})\nVG g 0 DC {} AC 1 PWL(0 {} 1u {})\nVS s 0 0\nVB b 0 DC {} AC 0.2 PWL(0 {} 1u {})\n.model mm {kind}(LEVEL={level} VTO={} KP=50u TOX=30n IS=1u JS=1e4 CGSO=1m CGDO=2m CGBO=3m CJ=1e3 CJSW=1m {narrow} {series})\n.options GMIN=0 RELTOL=1e-9 ABSTOL=1e-13 VNTOL=1e-11\n",
                                    p * drain,
                                    p * drain,
                                    p * (drain + 0.1),
                                    p * gate,
                                    p * gate,
                                    p * (gate + 0.3),
                                    p * bulk,
                                    p * bulk,
                                    p * (bulk - 0.1),
                                    p,
                                );
                                for index in 0..if parallel { 3 } else { 1 } {
                                    let m = if parallel { "M=1" } else { multiplier };
                                    text.push_str(&format!("M{index} d g s b mm L=1u W=0.5u AD=2p AS=3p PD=4u PS=5u {m}\n"));
                                }
                                text.push_str(".end\n");
                                Netlist::parse(&text).unwrap()
                            };
                            let engine = Engine::new(SimulationConfig {
                                spice_dialect: dialect,
                                integration_method: IntegrationMethod::BackwardEuler,
                                locked_time_grid: Some(std::sync::Arc::new(vec![
                                    0.0, 0.5e-6, 1e-6,
                                ])),
                                ..Default::default()
                            });
                            let scalar = deck(false);
                            let parallel = deck(true);
                            let close = |actual: f64, expected: f64| {
                                assert!(
                                    (actual - expected).abs() < 1e-10 + expected.abs() * 2e-7,
                                    "{context}: {actual} vs {expected}"
                                );
                            };
                            match analysis {
                                "dc" => {
                                    let actual = engine.run_dc_op(&scalar).unwrap();
                                    let expected = engine.run_dc_op(&parallel).unwrap();
                                    assert_eq!(actual.branch_names, expected.branch_names);
                                    for (a, b) in
                                        actual.branch_currents.iter().zip(&expected.branch_currents)
                                    {
                                        close(*a, *b);
                                    }
                                }
                                "ac" => {
                                    let actual = engine.run_ac(&scalar, &[1e3, 1e6]).unwrap();
                                    let expected = engine.run_ac(&parallel, &[1e3, 1e6]).unwrap();
                                    for (a, b) in actual.iter().zip(&expected) {
                                        assert_eq!(a.branch_names, b.branch_names);
                                        for (x, y) in a.currents.iter().zip(&b.currents) {
                                            close(x.re, y.re);
                                            close(x.im, y.im);
                                        }
                                    }
                                }
                                "tran" => {
                                    let actual = engine.run_tran(&scalar, 1e-6, 0.5e-6).unwrap();
                                    let expected =
                                        engine.run_tran(&parallel, 1e-6, 0.5e-6).unwrap();
                                    assert_eq!(actual.time, expected.time);
                                    for source in ["VD", "VG", "VS", "VB"] {
                                        let a = actual
                                            .try_branch_current_waveform_named(source)
                                            .unwrap();
                                        let b = expected
                                            .try_branch_current_waveform_named(source)
                                            .unwrap();
                                        for (x, y) in a.iter().zip(b) {
                                            close(*x, *y);
                                        }
                                    }
                                    assert_eq!(
                                        engine.convergence_quality().force_accepted_points,
                                        0
                                    );
                                }
                                _ => unreachable!(),
                            }
                        }
                    }
                }
            }
        }
    }
}

// Independent saturation law: inversion charge is 2*CoxWL*Vov/3,
// partitioned 40/60 (BSIM1 XPART!=0 selects 0/100). BSIM2 also has
// Qbulk=CoxWL*(PHI-Vbs)/3 at K1=K2=ETA0=0.
fn legacy_bsim_saturation_capacitance(level: i32, xpart: i32) -> [[f64; 4]; 4] {
    let c = 3.453e-13 / (0.03 * 1e-4) * 1e4 * 1.8e-6 * 0.9e-6 * 3.0;
    let mut matrix = [[0.0; 4]; 4]; // D,G,S,B
    if level == 4 || xpart <= 1 {
        let drain = if level == 4 && xpart != 0 {
            0.0
        } else {
            4.0 / 15.0
        };
        matrix[0][1] = -drain * c;
        matrix[0][2] = drain * c;
        matrix[1][1] = (2.0 / 3.0) * c;
        matrix[1][2] = -(2.0 / 3.0) * c;
        matrix[2][1] = -(2.0 / 3.0 - drain) * c;
        matrix[2][2] = (2.0 / 3.0 - drain) * c;
        if level == 5 {
            matrix[1][2] += c / 3.0;
            matrix[1][3] -= c / 3.0;
            matrix[3][2] -= c / 3.0;
            matrix[3][3] += c / 3.0;
        }
    }
    for (negative, cap) in [
        (2, 2e-10 * 1.8e-6 * 3.0),
        (0, 3e-10 * 1.8e-6 * 3.0),
        (3, 4e-10 * if level == 4 { 1e-6 } else { 0.9e-6 } * 3.0),
    ] {
        matrix[1][1] += cap;
        matrix[1][negative] -= cap;
        matrix[negative][1] -= cap;
        matrix[negative][negative] += cap;
    }
    matrix
}

fn legacy_bsim_charge_card(level: i32, kind: &str, xpart: i32) -> String {
    format!(
        ".model mm {kind}(LEVEL={level} TOX=.03 VFB=-.7 PHI=.6 K1=0 K2=0 ETA=0 ETA0=0 VBB=-5 VDD=5 XPART={xpart} CGSO=2e-10 CGDO=3e-10 CGBO=4e-10 DL=.1 DW=.2 MUZ=0 MUS=0 MU0=0 MUS0=0 MU30=0)\n.options GMIN=0 RELTOL=1e-9 ABSTOL=1e-17 VNTOL=1e-11\n"
    )
}

#[test]
fn legacy_bsim_ac_stamps_full_terminal_charge_matrix() {
    for level in [4, 5] {
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for xpart in [0, 1, 2] {
                let expected = legacy_bsim_saturation_capacitance(level, xpart);
                for reverse in [false, true] {
                    for (column, _) in expected[0].iter().enumerate() {
                        let mut deck = "Legacy BSIM AC charge\n".to_string();
                        for (index, (node, bias)) in ["d", "g", "s", "b"]
                            .into_iter()
                            .zip([2.9, 1.9, 0.4, 0.1])
                            .enumerate()
                        {
                            deck.push_str(&format!(
                                "V{node} {node} 0 DC {} AC {}\n",
                                p * bias,
                                usize::from(index == column)
                            ));
                        }
                        let pins = if reverse { "s g d b" } else { "d g s b" };
                        deck.push_str(&format!("M1 {pins} mm W=2u L=1u M=1.5 NF=2\n"));
                        // Reverse mode exchanges intrinsic terminals; overlap
                        // follows physical pins, so reverse its authored pair.
                        let card = legacy_bsim_charge_card(level, kind, xpart);
                        deck.push_str(&if reverse {
                            card.replace("CGSO=2e-10 CGDO=3e-10", "CGSO=3e-10 CGDO=2e-10")
                        } else {
                            card
                        });
                        deck.push_str(".end\n");
                        let netlist = Netlist::parse(&deck).unwrap();
                        let result = native_engine(level)
                            .resolved_for_netlist(&netlist)
                            .run_ac(&netlist, &[1e6])
                            .unwrap();
                        for (row, source) in ["VD", "VG", "VS", "VB"].into_iter().enumerate() {
                            let index = result[0]
                                .branch_names
                                .iter()
                                .position(|name| name.eq_ignore_ascii_case(source))
                                .unwrap();
                            let capacitance =
                                -result[0].currents[index].im / (2.0 * std::f64::consts::PI * 1e6);
                            // External voltages stay forward; only M1's pin
                            // names reverse. The external reference is unchanged.
                            assert!(
                                (capacitance - expected[row][column]).abs() < 2e-27,
                                "L{level} {kind} XPART={xpart} reverse={reverse} ({row},{column}): {capacitance:e} vs {:e}",
                                expected[row][column]
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn legacy_bsim_transient_currents_integrate_terminal_charge() {
    use rspice_core::numerics::integration::IntegrationMethod;
    for level in [4, 5] {
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for xpart in [0, 1, 2] {
                for method in [
                    IntegrationMethod::BackwardEuler,
                    IntegrationMethod::Trapezoidal,
                    IntegrationMethod::Gear2,
                ] {
                    let deck = format!(
                        "Legacy BSIM transient charge\nVD d 0 {}\nVG g 0 DC {} PWL(0 {} 1u {})\nVS s 0 {}\nVB b 0 {}\nM1 d g s b mm W=2u L=1u M=1.5 NF=2\n{}\n.print tran ID(M1) IG(M1) IS(M1) IB(M1) I(VD) I(VG) I(VS) I(VB)\n.end\n",
                        p * 2.9,
                        p * 1.7,
                        p * 1.7,
                        p * 2.1,
                        p * 0.4,
                        p * 0.1,
                        legacy_bsim_charge_card(level, kind, xpart)
                    );
                    let netlist = Netlist::parse(&deck).unwrap();
                    let engine = Engine::new(native_config(
                        level,
                        SimulationConfig {
                            integration_method: method,
                            locked_time_grid: Some(std::sync::Arc::new(vec![
                                0.0, 0.2e-6, 0.4e-6, 0.6e-6, 0.8e-6, 1e-6,
                            ])),
                            ..Default::default()
                        },
                    ))
                    .resolved_for_netlist(&netlist);
                    let result = engine.run_tran(&netlist, 1e-6, 0.2e-6).unwrap();
                    let expected = legacy_bsim_saturation_capacitance(level, xpart);
                    for (row, (source, parameter)) in
                        [("VD", "id"), ("VG", "ig"), ("VS", "is"), ("VB", "ib")]
                            .into_iter()
                            .enumerate()
                    {
                        let waveform = result.try_branch_current_waveform_named(source).unwrap();
                        let reported = result
                            .try_device_op_waveform_named("M1", parameter)
                            .unwrap();
                        for (index, &time) in result.time.iter().enumerate().skip(1) {
                            // The gate's ramp gives a constant current, which
                            // every method follows exactly from its first step.
                            let current = -p * expected[row][1] * 0.4 / 1e-6;
                            assert!(
                                (waveform[index] - current).abs() < 1e-12,
                                "L{level} {kind} XPART={xpart} {method:?} {source} t={time}: {:e} vs {current:e}",
                                waveform[index]
                            );
                            assert!(
                                (reported[index] + waveform[index]).abs() < 1e-14,
                                "terminal report {parameter}: {} vs {}",
                                reported[index],
                                -waveform[index]
                            );
                        }
                    }
                    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                }
            }
        }
    }
}

#[test]
fn legacy_bsim_invalid_sizing_is_rejected_before_analysis() {
    for level in [4, 5] {
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for (geometry, model, reason) in [
                ("W=0 L=1u", "TOX=0.03", "W"),
                ("W=-1u L=1u", "TOX=0.03", "W"),
                ("W=0.5u L=0", "TOX=0.03", "L"),
                ("W=0.5u L=-1u", "TOX=0.03", "L"),
                ("W=0.5u L=1u", "TOX=0.03 DL=1", "effective"),
                ("W=0.5u L=1u", "TOX=0.03 DL=2", "effective"),
                ("W=0.5u L=1u", "TOX=0.03 DW=0.5", "effective"),
                ("W=0.5u L=1u", "TOX=0.03 DW=1", "effective"),
                ("W=0.5u L=1u", "TOX=0", "TOX"),
                ("W=0.5u L=1u", "TOX=-0.03", "TOX"),
                ("W=0.5u L=1u", "TOX=1e-320", "TOX"),
                ("W=0.5u L=0.1u", "TOX=0.03 LVFB=1e308", "size-dependent"),
                ("W=0.5u L=1u", "TOX=0.03 WPHI=1e308", "size-dependent"),
                (
                    "W=1u L=1e-300",
                    "TOX=0.03 MUZ=1e308 MU0=1e308",
                    "size-dependent",
                ),
            ] {
                let netlist = Netlist::parse(&format!(
                    "Invalid legacy BSIM sizing\nVD d 0 {}\nVG g 0 {}\nM1 d g 0 0 mm {geometry}\n.model mm {kind}(LEVEL={level} {model})\n.end\n", p * 2.0, p * 1.5,
                )).unwrap();
                let engine = native_engine(level).resolved_for_netlist(&netlist);
                for error in [
                    engine.run_dc_op(&netlist).unwrap_err(),
                    engine.run_ac(&netlist, &[1000.0]).unwrap_err(),
                    engine.run_tran(&netlist, 1e-9, 1e-9).unwrap_err(),
                ] {
                    let error = error.to_string();
                    assert!(
                        error.contains("M1")
                            && error.contains("model 'MM'")
                            && error.contains(reason),
                        "L{level} {kind} {geometry} {model}: {error}"
                    );
                }
            }
        }
    }
}

#[test]
fn legacy_bsim_valid_effective_geometry_preserves_channel_current() {
    for level in [4, 5] {
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for (dl, dw) in [(0.2, 0.1), (-0.2, -0.1)] {
                let solve = |width, length, dl, dw| {
                    let netlist = Netlist::parse(&format!(
                        "Valid legacy BSIM sizing\nVD d 0 {}\nVG g 0 {}\nM1 d g 0 0 mm W={width}u L={length}u M=2.5 NF=2\n.model mm {kind}(LEVEL={level} TOX=0.03 VFB=-0.7 PHI=0.6 MUZ=400 MUS=500 VDD=2 MU0=400 MUS0=500 LVFB=0.05 WVFB=0.01 DL={dl} DW={dw})\n.end\n", p * 2.0, p * 1.5,
                    )).unwrap();
                    let dc = native_engine(level)
                        .resolved_for_netlist(&netlist)
                        .run_dc_op(&netlist)
                        .unwrap();
                    dc.branch_currents[dc
                        .branch_names
                        .iter()
                        .position(|name| name.eq_ignore_ascii_case("VD"))
                        .unwrap()]
                };
                let actual = solve(0.5, 1.0, dl, dw);
                let expected = solve(0.5 - dw, 1.0 - dl, 0.0, 0.0);
                assert!(actual.abs() > 1e-6);
                assert!(
                    (actual - expected).abs() < expected.abs() * 1e-10,
                    "L{level} {kind} DL={dl} DW={dw}: {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn legacy_bsim_defaults_and_family_limits_are_validated() {
    let netlist = |level, model| {
        Netlist::parse(&format!(
        "Legacy BSIM model defaults\nVD d 0 2\nVG g 0 1.5\nM1 d g 0 0 mm W=0.5u L=1u\n.model mm NMOS(LEVEL={level} {model})\n.end\n"
    )).unwrap()
    };
    // BSIM1's zero-TOX default is not a usable oxide; BSIM2 defaults to 0.03 um.
    let error = Engine::default()
        .build_circuit(&netlist(4, ""))
        .unwrap_err()
        .to_string();
    assert!(error.contains("TOX"), "{error}");
    native_engine(5).run_dc_op(&netlist(5, "")).unwrap();
    for params in [
        "PHI=0",
        "PHI=-0.1",
        "PHI=0.6 LPHI=-1",
        "TEMP=-273",
        "TEMP=-300",
    ] {
        let error = native_engine(5)
            .build_circuit(&netlist(5, params))
            .unwrap_err()
            .to_string();
        assert!(error.contains("size-dependent"), "{params}: {error}");
    }
    // b1temp.c floors PHI, K1 and K2 after size dependence is applied.
    let solve = |model| {
        let result = Engine::default().run_dc_op(&netlist(4, model)).unwrap();
        result.branch_currents[result
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("VD"))
            .unwrap()]
    };
    let actual = solve("TOX=0.03 VFB=-0.7 MUZ=400 MUS=500 VDD=2 PHI=-1 K1=-1 K2=-1");
    let expected = solve("TOX=0.03 VFB=-0.7 MUZ=400 MUS=500 VDD=2 PHI=0.1 K1=0 K2=0");
    assert_eq!(actual, expected);
    assert!(actual.abs() > 1e-6);
}

#[test]
fn native_mos_rejects_invalid_multiplicity_and_unrepresentable_products() {
    for level in [1, 2, 3, 4, 5, 6, 9] {
        for parameters in [
            "M=0",
            "M=-1",
            "MULT=0",
            "NF=0",
            "NF=-1",
            "M=1e200 NF=1e200",
            "M=1e-200 NF=1e-200",
        ] {
            let netlist = Netlist::parse(&format!("invalid MOS multiplicity\nVD d 0 1\nVG g 0 1.5\nM1 d g 0 0 mm W=1u L=1u {parameters}\n.model mm NMOS(LEVEL={level} VTO=0.5)\n.end\n")).unwrap();
            let error = native_engine(level)
                .run_dc_op(&netlist)
                .expect_err("invalid multiplicity must not run as M=1")
                .to_string();
            assert!(
                error.contains("positive") && (error.contains("M") || error.contains("NF")),
                "L{level} {parameters}: {error}"
            );
        }
    }
}

#[test]
fn native_mos_rejects_overflowing_resolved_current_and_capacitance() {
    for level in [1, 2, 3, 4, 5, 6, 9] {
        // Exercise the active saturation parameter for each model family.
        let saturation = if matches!(level, 4 | 5) {
            "JS=1e200"
        } else {
            "IS=1e200"
        };
        let oxide = if matches!(level, 4 | 5) {
            "TOX=0.03"
        } else {
            ""
        };
        for (model, geometry, quantity) in [
            (saturation, "AD=1 AS=1", "saturation current"),
            ("IS=0 JS=1e200", "AD=1e200 AS=1e200", "saturation current"),
            ("IS=0 CBD=1e200", "", "capacitance"),
            ("IS=0 CBS=1e200", "", "capacitance"),
            ("IS=0 CJ=1e200", "AD=1 AS=1", "capacitance"),
            ("IS=0 CJSW=1e200", "PD=1 PS=1", "capacitance"),
            ("IS=0 CGBO=1e200", "", "capacitance"),
        ] {
            let netlist = Netlist::parse(&format!(
                "MOS overflow\nVD d 0 0\nVG g 0 -1\nVB b 0 0.2\nM1 d g 0 b mm L=1u W=1u M=1e200 {geometry}\n.model mm NMOS(LEVEL={level} KP=0 {oxide} {model})\n.end\n"
            )).unwrap();
            let engine = native_engine(level).resolved_for_netlist(&netlist);
            let error = engine
                .build_circuit(&netlist)
                .expect_err("overflow must not erase a contribution")
                .to_string();
            assert!(
                error.contains("M1") && error.contains(quantity),
                "L{level} {model}: {error}"
            );
        }
    }
}

#[test]
fn legacy_bsim_body_junctions_match_reference_laws() {
    use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
    use rspice_core::netlist::Netlist;
    use rspice_core::numerics::integration::IntegrationMethod;
    // BSIM1/2 fix the junction temperature at 27 C even for TEMP=85.
    // ngspice-46's CODATA 2014 pair yields -1.546496359873531e-7 A for
    // AD=2e-12, JS=1e4, VBS=-0.2. Evaluate the same law with SI constants.
    let vt = 300.15 * 1.380649e-23 / 1.602176634e-19;
    for level in [4, 5] {
        for temperature in [27, 85] {
            for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                for m in [1.0, 2.5] {
                    for (ad, source_area, js, saturation) in [
                        (0.0, 0.0, 0.0, [1e-15, 1e-15]),
                        (2e-12, 0.0, 1e4, [2e-8, 1e-15]),
                        (0.0, 3e-12, 1e4, [1e-15, 3e-8]),
                        (2e-12, 3e-12, 1e-8, [1e-15, 1e-15]),
                        (2e-12, 3e-12, 1e4, [2e-8, 3e-8]),
                    ] {
                        for bias in [-0.2, 0.0, 0.2] {
                            let context = format!(
                                "L{level} {kind} TEMP={temperature} M={m} AD={ad} AS={source_area} JS={js} VBS={bias}"
                            );
                            let netlist = Netlist::parse(&format!(
                                "Legacy BSIM junctions\nVD d 0 0\nVS s 0 0\nVG g 0 {}\nVB b 0 DC {} AC 1 PWL(0 {} 1u {})\nM1 d g s b mm L=1u W=1u M={m} AD={ad} AS={source_area}\n.model mm {kind}(LEVEL={level} VFB=-0.7 PHI=0.6 TOX=0.03 JS={js})\n.options TEMP={temperature} GMIN=0 RELTOL=1e-9 ABSTOL=1e-15 VNTOL=1e-12\n.end\n", -p, p * bias, p * bias, p * (bias + 0.01),
                            )).unwrap();
                            let engine = Engine::new(SimulationConfig {
                                spice_dialect: SpiceDialect::Ngspice,
                                integration_method: IntegrationMethod::BackwardEuler,
                                locked_time_grid: Some(std::sync::Arc::new(vec![
                                    0.0, 0.5e-6, 1e-6,
                                ])),
                                ..Default::default()
                            });
                            let dc = engine.run_dc_op(&netlist).unwrap();
                            let ac = engine.run_ac(&netlist, &[1e3]).unwrap();
                            let tran = engine.run_tran(&netlist, 1e-6, 0.5e-6).unwrap();
                            for (source, isat) in ["VD", "VS"].into_iter().zip(saturation) {
                                let law = |v: f64| {
                                    if v <= 0.0 {
                                        (m * isat * v / vt, m * isat / vt)
                                    } else {
                                        let e = (v / vt).exp();
                                        (m * isat * (e - 1.0), m * isat * e / vt)
                                    }
                                };
                                // Allow the minimum numerical junction shunt,
                                // while resolving the physical 1 fA saturation floor.
                                let close = |actual: f64, expected: f64| {
                                    assert!(
                                        (actual - expected).abs() < 2e-15 + expected.abs() * 1e-7,
                                        "{context} {source}: {actual} vs {expected}"
                                    );
                                };
                                let index = dc
                                    .branch_names
                                    .iter()
                                    .position(|n| n.eq_ignore_ascii_case(source))
                                    .unwrap();
                                close(dc.branch_currents[index], p * law(bias).0);
                                let index = ac[0]
                                    .branch_names
                                    .iter()
                                    .position(|n| n.eq_ignore_ascii_case(source))
                                    .unwrap();
                                close(ac[0].currents[index].re, law(bias).1);
                                close(ac[0].currents[index].im, 0.0);
                                for (&time, &current) in tran
                                    .time
                                    .iter()
                                    .zip(tran.try_branch_current_waveform_named(source).unwrap())
                                {
                                    close(current, p * law(bias + 0.01 * time / 1e-6).0);
                                }
                            }
                            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                        }
                    }
                }
            }
        }
    }
}

/// ngspice loads a BSIM1 or BSIM2 body junction's equivalent current as
/// cb - (gb - GMIN) * vb (b1ld.c:669-670, b2ld.c:663-664) while gb already
/// holds GMIN, so the converged junction carries GMIN twice. LTspice prints
/// the same currents. With the bulk at -1 V under a grounded 50u/10u NMOS,
/// I(VB) is LTspice 4.077325e-12 and ngspice 4.077325e-12 for both families,
/// against 2.02e-12 for level 1. On the default BSIM1 card (no mobility, so
/// the channel carries nothing) at VDS 50 mV, I(VDS) is LTspice -1.019331e-13
/// and ngspice -1.019330e-13: the drain junction's 2 * GMIN * 50 mV.
#[test]
fn legacy_bsim_junctions_carry_gmin_twice_as_ngspice_and_ltspice() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
        let run = |deck: String, source: &str| {
            let netlist = Netlist::parse(&deck).expect("deck parses");
            Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
                .run_dc_op(&netlist)
                .unwrap_or_else(|err| panic!("{dialect:?}: {err}"))
                .branch_current_named(source)
                .expect("source current")
        };
        for (card, expected) in [
            ("level=1 vto=0.7 kp=1e-4", 2.02e-12),
            ("level=4 tox=0.03 vdd=5", 4.077325e-12),
            ("level=5 tox=0.03 vdd=5", 4.077325e-12),
        ] {
            // LEVEL=5 is ngspice's BSIM2; the Best dialect runs it on EKV 2.6.
            if dialect == SpiceDialect::BestAvailable && card.starts_with("level=5 ") {
                continue;
            }
            let current = run(
                format!(
                    "junction gmin\nvb b 0 -1\nvg g 0 0\nm1 0 g 0 b nm l=10u w=50u\n\
                     .model nm nmos {card}\n.op\n.end\n"
                ),
                "vb",
            );
            assert!(
                (current - expected).abs() <= 1.0e-17,
                "{card} {dialect:?}: I(vb) = {current:e}, expected {expected:e}"
            );
        }
        let current = run(
            "default BSIM1\nvds d 0 0.05\nvgs g 0 1.8\nm1 d g 0 0 b1 l=10u w=50u\n\
             .model b1 nmos level=4 tox=0.03 vdd=5 rsh=35\n.op\n.end\n"
                .to_string(),
            "vds",
        );
        assert!(
            (current + 1.019331e-13).abs() <= 1.0e-18,
            "{dialect:?}: BSIM1 I(vds) = {current:e}, expected -1.019331e-13"
        );
    }
}

#[test]
fn native_mos_body_area_selection_matches_junction_equations() {
    use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
    use rspice_core::netlist::Netlist;
    use rspice_core::numerics::integration::IntegrationMethod;
    // Shockley current and its derivative, with the selected reverse law.
    // ngspice46 independently gives 2.280257 uA for IS=1n at VBS=0.2.
    for (dialect, classic_mos_model) in [
        (SpiceDialect::Ngspice, ClassicMosModel::Spice3),
        (SpiceDialect::Xyce, ClassicMosModel::Xyce),
    ] {
        // Compare the reference equations at the same thermal voltage.
        // The published ngspice-46 and Xyce 7.10 values use older k/q pairs.
        let vt = 300.15 * 1.380649e-23 / 1.602176634e-19;
        for level in [1, 2, 3, 6, 9] {
            if dialect == SpiceDialect::Xyce && level == 9 {
                continue; // Xyce LEVEL=9 selects BSIM3.
            }
            let engine = Engine::new(SimulationConfig {
                spice_dialect: dialect,
                classic_mos_model,
                integration_method: IntegrationMethod::BackwardEuler,
                locked_time_grid: Some(std::sync::Arc::new(vec![0.0, 0.5e-6, 1e-6])),
                ..Default::default()
            });
            for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                // Reference saturation currents per instance, in [drain, source] order.
                for (ad, source_area, js, saturation) in [
                    (0.0, 0.0, 1e4, [1e-9, 1e-9]),
                    (2e-12, 0.0, 1e4, [1e-9, 1e-9]),
                    (0.0, 3e-12, 1e4, [1e-9, 1e-9]),
                    (2e-12, 3e-12, 1e4, [2e-8, 3e-8]),
                    (2e-12, 3e-12, 0.0, [1e-9, 1e-9]),
                ] {
                    for bias in [-0.2, 0.2] {
                        let context = format!(
                            "{dialect:?} L{level} {kind} AD={ad} AS={source_area} JS={js} VBS={bias}"
                        );
                        let netlist = Netlist::parse(&format!(
                            "MOS body area selection\nVD d 0 0\nVS s 0 0\nVG g 0 {}\nVB b 0 DC {} AC 1 PWL(0 {} 1u {})\nM1 d g s b mm L=1u W=1u M=2.5 AD={ad} AS={source_area}\n.model mm {kind}(LEVEL={level} VTO={} KP=0 KC=0 TOX=1 IS=1n JS={js})\n.options TEMP=27 TNOM=27 GMIN=0 RELTOL=1e-9 ABSTOL=1e-14 VNTOL=1e-12\n.end\n",
                            -p, p * bias, p * bias, p * (bias + 0.01), p,
                        )).unwrap();
                        let dc = engine.run_dc_op(&netlist).unwrap();
                        let ac = engine.run_ac(&netlist, &[1e3]).unwrap();
                        let tran = engine.run_tran(&netlist, 1e-6, 0.5e-6).unwrap();
                        for (source, isat) in ["VD", "VS"].into_iter().zip(saturation) {
                            let isat = 2.5 * isat;
                            // Every bias here is past -3 Vt, where ngspice's
                            // MOS3 and MOS9 run a cubic tail: at VBS=-0.2 V
                            // ngspice-46 gives each junction -2.4927311851e-9 A
                            // and 1.0903222302e-10 S, where MOS1 gives -2.5e-9 A
                            // and 0 S.
                            let law = |v: f64| {
                                if v < 0.0 {
                                    if classic_mos_model == ClassicMosModel::Xyce {
                                        (isat * v / vt, isat / vt)
                                    } else if matches!(level, 3 | 9) {
                                        let arg = (3.0 * vt / (v * std::f64::consts::E)).powi(3);
                                        (-isat * (1.0 + arg), isat * 3.0 * arg / v)
                                    } else {
                                        (-isat, 0.0)
                                    }
                                } else {
                                    let e = (v / vt).exp();
                                    (isat * (e - 1.0), isat * e / vt)
                                }
                            };
                            let close = |actual: f64, expected: f64| {
                                assert!(
                                    (actual - expected).abs() < 1e-13 + expected.abs() * 1e-7,
                                    "{context} {source}: {actual} vs {expected}"
                                );
                            };
                            let index = dc
                                .branch_names
                                .iter()
                                .position(|n| n.eq_ignore_ascii_case(source))
                                .unwrap();
                            close(dc.branch_currents[index], p * law(bias).0);
                            let index = ac[0]
                                .branch_names
                                .iter()
                                .position(|n| n.eq_ignore_ascii_case(source))
                                .unwrap();
                            close(ac[0].currents[index].re, law(bias).1);
                            close(ac[0].currents[index].im, 0.0);
                            let waveform = tran.try_branch_current_waveform_named(source).unwrap();
                            for (&time, &current) in tran.time.iter().zip(waveform) {
                                close(current, p * law(bias + 0.01 * time / 1e-6).0);
                            }
                        }
                        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                    }
                }
            }
        }
    }
}

/// Under `.options gmin=0` a reverse level-1 bulk junction loads no GMIN,
/// not even the 1e-15 S nodal floor. At VBS=-3 V, M=2.5 and IS=1n the drain
/// junction draws M*IS, -2.5e-9 A, in ngspice-46 and QSPICE, and Xyce 7.10's
/// linear -2.8997625861835384e-7 A; the floor added 3e-15 A in each.
#[test]
fn a_reverse_mos_junction_loads_no_gmin_under_gmin_zero() {
    let netlist = Netlist::parse(
        "MOS junction under gmin=0\nVD d 0 0\nVS s 0 0\nVG g 0 -1\nVB b 0 DC -3\n\
         M1 d g s b mm L=1u W=1u M=2.5 AD=0 AS=0\n\
         .model mm NMOS(LEVEL=1 VTO=1 KP=0 KC=0 TOX=1 IS=1n)\n\
         .options TEMP=27 TNOM=27 GMIN=0 RELTOL=1e-9 ABSTOL=1e-14 VNTOL=1e-12\n.end\n",
    )
    .expect("deck parses");
    // Xyce's linear branch is M*IS*VBS/Vt. Match the voltage scale of
    // the recorded Xyce 7.10 sample before checking for a spurious floor.
    let xyce_vt = 300.15 * 1.3806226e-23 / 1.6021918e-19;
    let vt = 300.15 * 1.380649e-23 / 1.602176634e-19;
    let xyce = -2.899_762_586_183_538_4e-7 * xyce_vt / vt;
    for (classic_mos_model, oracle) in [
        (ClassicMosModel::Native, -2.5e-9),
        (ClassicMosModel::Spice3, -2.5e-9),
        (ClassicMosModel::Xyce, xyce),
    ] {
        let current = Engine::new(SimulationConfig {
            classic_mos_model,
            ..Default::default()
        })
        .run_dc_op(&netlist)
        .expect("operating point")
        .branch_current_named("vd")
        .expect("VD");
        assert!(
            (current - oracle).abs() <= 1e-18,
            "{classic_mos_model:?}: I(VD) {current:e}, oracle {oracle:e}"
        );
    }
}

#[test]
fn native_mos_multiplicity_matches_parallel_dc() {
    check_native_mos_parallel_equivalence("dc");
}

#[test]
fn native_mos_multiplicity_matches_parallel_ac() {
    check_native_mos_parallel_equivalence("ac");
}

#[test]
fn native_mos_multiplicity_matches_parallel_transient() {
    check_native_mos_parallel_equivalence("tran");
}

#[test]
fn native_mos_terminal_reports_include_body_junction_currents() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for level in [1, 2, 3, 4, 5, 6, 9] {
            if level == 9 && dialect == SpiceDialect::Xyce {
                continue; // Xyce LEVEL=9 selects the separate BSIM3 implementation.
            }
            let legacy = if matches!(level, 4 | 5) {
                "TOX=.03 VFB=-.7 PHI=.6 VBB=-5 VDD=5"
            } else {
                ""
            };
            for (kind, polarity) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                for series in ["", "RD=20 RS=10"] {
                    for (drain, gate, bulk) in
                        [(0.0, -1.0, 0.2), (0.8, 1.5, -0.1), (-0.2, 1.5, -0.3)]
                    {
                        let netlist = Netlist::parse(&format!(
                            "MOS terminal currents\nVD d 0 {}\nVG g 0 {}\nVS s 0 0\nVB b 0 {}\nM1 d g s b mm L=1u W=2u M=3\n.model mm {kind}(LEVEL={level} VTO={} IS=1u {legacy} {series})\n.options RELTOL=1e-8 ABSTOL=1e-12 VNTOL=1e-10\n.end\n",
                            polarity * drain, polarity * gate, polarity * bulk, polarity,
                        )).unwrap();
                        let (result, report) = Engine::new(SimulationConfig {
                            spice_dialect: dialect,
                            ..Default::default()
                        })
                        .run_dc_op_with_report(&netlist)
                        .unwrap();
                        let entry = report
                            .entries
                            .iter()
                            .find(|entry| entry.name == "M1")
                            .unwrap();
                        for (parameter, source) in
                            [("id", "VD"), ("ig", "VG"), ("is", "VS"), ("ib", "VB")]
                        {
                            let reported = entry
                                .params
                                .iter()
                                .find(|(name, _)| *name == parameter)
                                .unwrap_or_else(|| panic!("missing {parameter}: {entry:?}"))
                                .1;
                            let index = result
                                .branch_names
                                .iter()
                                .position(|name| name.eq_ignore_ascii_case(source))
                                .unwrap();
                            let expected = -result.branch_currents[index];
                            assert!(
                                (reported - expected).abs() < 2e-11 + 1e-7 * expected.abs(),
                                "{dialect:?} {kind} L{level} {series}, bias=({drain},{gate},{bulk}) {parameter}: {reported} vs {expected}"
                            );
                            assert_eq!(
                                result.try_dc_observable_named(&format!("M1:{parameter}")),
                                Some(reported)
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn native_mos_terminal_reports_include_transient_displacement() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::numerics::integration::IntegrationMethod;
    for method in [
        IntegrationMethod::BackwardEuler,
        IntegrationMethod::Trapezoidal,
        IntegrationMethod::Gear2,
    ] {
        for gate_bias in [-1.0, 1.2] {
            for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
                for level in [1, 2, 3, 4, 5, 6, 9] {
                    if level == 9 && dialect == SpiceDialect::Xyce {
                        continue;
                    }
                    let legacy = if matches!(level, 4 | 5) {
                        "TOX=.03 VFB=-.7 PHI=.6 VBB=-5 VDD=5"
                    } else {
                        ""
                    };
                    for (kind, polarity) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                        for series in ["", "RD=20 RS=10"] {
                            let netlist = Netlist::parse(&format!(
                        "MOS transient terminal currents\nVD d 0 PWL(0 0 1u {} 2u 0)\nVG g 0 DC {} PWL(0 {} 1u {} 2u {})\nVS s 0 0\nVB b 0 PWL(0 0 1u {} 2u 0)\nM1 d g s b mm L=1u W=2u M=3\n.model mm {kind}(LEVEL={level} VTO={} IS=1p CGSO=1m CGDO=2m CGBO=3m CBS=2n CBD=3n {legacy} {series})\n.options RELTOL=1e-8 ABSTOL=1e-12 VNTOL=1e-10\n.print tran ID(M1) IG(M1) IS(M1) IB(M1) I(VD) I(VG) I(VS) I(VB)\n.end\n",
                        0.2 * polarity, gate_bias * polarity, gate_bias * polarity, (gate_bias + 0.5) * polarity, gate_bias * polarity, -0.1 * polarity, polarity,
                    )).unwrap();
                            let engine = Engine::new(SimulationConfig {
                                spice_dialect: dialect,
                                integration_method: method,
                                locked_time_grid: Some(std::sync::Arc::new(vec![
                                    0.0, 0.5e-6, 1e-6, 1.5e-6, 2e-6,
                                ])),
                                ..Default::default()
                            });
                            let result = engine.run_tran(&netlist, 2e-6, 0.5e-6).unwrap();
                            for (parameter, source) in
                                [("ID", "VD"), ("IG", "VG"), ("IS", "VS"), ("IB", "VB")]
                            {
                                let actual = result
                                    .try_device_op_waveform_named("M1", parameter)
                                    .unwrap_or_else(|| panic!("missing {parameter}"));
                                let expected =
                                    result.try_branch_current_waveform_named(source).unwrap();
                                assert_eq!(actual.len(), result.time.len());
                                for (index, (reported, source_current)) in
                                    actual.iter().zip(expected).enumerate()
                                {
                                    assert!(
                                        (reported + source_current).abs()
                                            < 2e-10 + 1e-7 * source_current.abs(),
                                        "{method:?} gate={gate_bias}, {dialect:?} {kind} L{level} {series}, {parameter} at {}: {reported} vs {}",
                                        result.time[index],
                                        -source_current
                                    );
                                }
                            }
                            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn native_mos_terminal_reports_preserve_individual_tied_pin_currents() {
    use rspice_core::numerics::integration::IntegrationMethod;
    for (kind, polarity) in [("NMOS", 1.0), ("PMOS", -1.0)] {
        for pins in [
            ["x", "g", "x", "x"],
            ["g", "g", "x", "x"],
            ["x", "g", "g", "x"],
            ["x", "g", "x", "g"],
        ] {
            let netlist = Netlist::parse(&format!(
                "tied MOS pins\nVX x 0 0\nVG g 0 DC {} PWL(0 {} 1u {} 2u {})\nM1 {} mm L=1u W=1u\n.model mm {kind}(LEVEL=1 KP=0 VTO={} IS=0 CGSO=1m CGDO=2m CGBO=3m)\n.options GMIN=0\n.print tran ID(M1) IG(M1) IS(M1) IB(M1) I(VG)\n.end\n",
                -polarity, -polarity, -0.5 * polarity, -polarity, pins.join(" "), polarity,
            )).unwrap();
            let result = Engine::new(SimulationConfig {
                integration_method: IntegrationMethod::BackwardEuler,
                locked_time_grid: Some(std::sync::Arc::new(vec![0.0, 1e-6, 2e-6])),
                ..Default::default()
            })
            .run_tran(&netlist, 2e-6, 1e-6)
            .unwrap();
            for row in 1..result.time.len() {
                let slope = if row == 1 {
                    0.5e6 * polarity
                } else {
                    -0.5e6 * polarity
                };
                let pin_slope = pins.map(|pin| if pin == "g" { slope } else { 0.0 });
                let gs = 1e-9 * (pin_slope[1] - pin_slope[2]);
                let gd = 2e-9 * (pin_slope[1] - pin_slope[0]);
                let gb = 3e-9 * (pin_slope[1] - pin_slope[3]);
                for (parameter, expected) in
                    [("ID", -gd), ("IG", gs + gd + gb), ("IS", -gs), ("IB", -gb)]
                {
                    let actual = result
                        .try_device_op_waveform_named("M1", parameter)
                        .unwrap()[row];
                    assert!(
                        (actual - expected).abs() < 2e-12,
                        "{kind} {pins:?}, {parameter}: {actual} vs {expected}"
                    );
                }
            }
        }
    }
}

#[cfg(feature = "parallel")]
#[test]
fn native_mos_terminal_reports_match_between_serial_and_parallel_history() {
    use rspice_core::numerics::integration::IntegrationMethod;
    // Cross the 2048-device parallel threshold with a topology eligible for
    // the cached classic-MOS transient path and nonzero body/gate charge.
    let mut deck = String::from(
        "parallel MOS currents\nVD d 0 DC 0.2 PWL(0 0.2 1u 0.4 2u 0.2)\nVG g 0 DC -1 PWL(0 -1 1u -0.5 2u -1)\nVS s 0 0\n.model mm NMOS(LEVEL=1 VTO=1 IS=1p CGSO=1m CGDO=2m CBS=2n CBD=3n)\n.options RELTOL=1e-8 ABSTOL=1e-12 VNTOL=1e-10\n",
    );
    for index in 0..2048 {
        deck.push_str(&format!("M{index} d g s 0 mm L=1u W=1u\n"));
    }
    deck.push_str(".print tran ID(M0) IG(M0) IS(M0) IB(M0) ID(M2047) IG(M2047) IS(M2047) IB(M2047) I(VD) I(VG) I(VS)\n.end\n");
    for level in [1, 4, 5] {
        let model = if level == 1 {
            deck.clone()
        } else {
            deck.replace(
                "LEVEL=1 VTO=1",
                &format!("LEVEL={level} VFB=-0.7 PHI=0.6 TOX=0.03 VBB=-5"),
            )
            .replace(
                "DC -1 PWL(0 -1 1u -0.5 2u -1)",
                "DC 1.5 PWL(0 1.5 1u 2 2u 1.5)",
            )
            .replace(
                "CGSO=1m CGDO=2m CBS=2n CBD=3n",
                "CGSO=1p CGDO=2p CBS=2f CBD=3f",
            )
        };
        let netlist = Netlist::parse(&model).unwrap();
        let solve = |workers| {
            let mut config = SimulationConfig {
                integration_method: IntegrationMethod::Trapezoidal,
                locked_time_grid: Some(std::sync::Arc::new(vec![0.0, 0.5e-6, 1e-6, 1.5e-6, 2e-6])),
                ..Default::default()
            };
            config.resource_limits.max_parallel_workers = workers;
            let engine = Engine::new(native_config(level, config));
            let result = engine.run_tran(&netlist, 2e-6, 0.5e-6).unwrap();
            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
            result
        };
        let serial = solve(1);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let parallel = pool.install(|| solve(2));
        assert_eq!(serial.time, parallel.time);
        for device in ["M0", "M2047"] {
            for (parameter, source) in [("ID", "VD"), ("IG", "VG"), ("IS", "VS")] {
                let first = serial
                    .try_device_op_waveform_named(device, parameter)
                    .unwrap();
                let second = parallel
                    .try_device_op_waveform_named(device, parameter)
                    .unwrap();
                assert_eq!(first, second, "{device}:{parameter}");
                let probes = parallel.try_branch_current_waveform_named(source).unwrap();
                for (reported, source_current) in second.iter().zip(probes) {
                    assert!(
                        (reported + source_current / 2048.0).abs() < 2e-10 + 1e-7 * reported.abs()
                    );
                }
            }
            assert_eq!(
                serial.try_device_op_waveform_named(device, "IB"),
                parallel.try_device_op_waveform_named(device, "IB")
            );
        }
    }
}

#[test]
fn compact_three_terminal_mos_rejects_non_vdmos_model() {
    let deck = "* compact mos syntax policy\n\
                vdd d 0 dc 1.8\n\
                vg g 0 dc 1.0\n\
                m1 d g 0 nmod w=1u l=0.1u\n\
                .model nmod NMOS (LEVEL=1 VTO=0.6 KP=100u)\n\
                .op\n\
                .end\n";
    let message = run(deck).expect_err("ordinary MOS must keep an explicit bulk node");
    assert!(
        message.contains("bulk") || message.contains("four-node") || message.contains("VDMOS"),
        "error should explain compact MOS syntax is VDMOS-only, got: {message}"
    );
}

#[test]
fn compact_known_advanced_mos_level_fails_closed_before_bulk_syntax_policy() {
    let deck = "* compact MVS MOS level policy\n\
                vdd d 0 dc 1.8\n\
                vg g 0 dc 1.0\n\
                m1 d g 0 nmod w=1u l=0.1u\n\
                .model nmod NMOS (LEVEL=2000)\n\
                .op\n\
                .end\n";
    let message = run(deck).expect_err("MVS LEVEL=2000 must fail closed as unsupported");
    assert!(
        message.contains("LEVEL=2000") && message.contains("MVS"),
        "error should identify the unsupported MVS level, got: {message}"
    );
    assert!(
        message.contains("Verilog-A-to-Rust") && message.contains("codegen"),
        "error should describe the exact generated-model implementation path, got: {message}"
    );
    assert!(
        !message.contains("bulk") && !message.contains("VDMOS"),
        "advanced unsupported level policy must not be masked by compact MOS syntax wording: {message}"
    );
}

#[test]
fn fractional_mos_level_is_rejected_instead_of_truncated() {
    for level in [14.9, 18.5] {
        let deck = op_deck(
            &format!(".model nmod NMOS (LEVEL={level} VTH0=0.5 TOXE=1.4n NDEP=3e18)"),
            "",
        );
        let message = run(&deck).expect_err("fractional MOS LEVEL must be rejected");

        assert!(
            message.contains(&format!("LEVEL={level}")) && message.contains("integer"),
            "error should explain the invalid fractional level, got: {message}"
        );
    }
}

#[test]
fn unresolved_mos_level_selector_fails_closed() {
    let deck = op_deck(
        ".model nmod NMOS (LEVEL={native_level} VTH0=0.5 TOXE=1.4n NDEP=3e18)",
        "",
    );
    let message = run(&deck).expect_err("unresolved MOS LEVEL selector must not fall back to MOS1");

    assert!(
        message.contains("MOSFET") && message.contains("LEVEL"),
        "error should identify the MOS LEVEL selector, got: {message}"
    );
    assert!(
        message.contains("unresolved") && message.contains("finite integer"),
        "error should explain unresolved selectors must be finite integers, got: {message}"
    );
}

#[test]
fn non_numeric_mos_level_selector_fails_closed() {
    let deck = op_deck(
        ".model nmod NMOS (LEVEL=\"54\" VTH0=0.5 TOXE=1.4n NDEP=3e18)",
        "",
    );
    let message =
        run(&deck).expect_err("non-numeric MOS LEVEL selector must not fall back to MOS1");

    assert!(
        message.contains("MOSFET") && message.contains("LEVEL"),
        "error should identify the MOS LEVEL selector, got: {message}"
    );
    assert!(
        message.contains("non-numeric") && message.contains("finite integer"),
        "error should explain string selectors must be finite integers, got: {message}"
    );
}

#[test]
fn bsim_level_without_native_model_is_rejected() {
    // LEVEL=53 (BSIM3v3.2-class) has no native port; the rejection must
    // name the family and list the natively supported BSIM levels.
    let deck = op_deck(".model nmod NMOS (LEVEL=53 VTH0=0.5)", "");
    let message = run(&deck).expect_err("LEVEL=53 must not silently run the approximation");
    assert!(
        message.contains("BSIM3v3"),
        "error names the model family: {message}"
    );
    assert!(
        !message.contains("allow_simplified_mos"),
        "error must not advertise a simplified fallback: {message}"
    );
    assert!(
        message.contains("14 and 54 (BSIM4"),
        "error lists the native BSIM4 levels: {message}"
    );
}

#[test]
fn level9_bsim3_only_selectors_route_to_bsim3_not_mos9() {
    for selector in ["ACM=1", "CALCACM=1", "BINUNIT=1", "PARAMCHK=0"] {
        let deck = op_deck(&format!(".model nmod NMOS (LEVEL=9 {selector})"), "");
        let report = run_report(&deck).unwrap_or_else(|err| {
            panic!("LEVEL=9 with BSIM3-only selector {selector} should run as BSIM3: {err}")
        });
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
            .expect("m1 OP entry");
        assert_eq!(
            entry.device_kind, "BSIM3",
            "LEVEL=9 {selector} must not silently fall through to MOS9"
        );
    }
}

#[test]
fn level9_deferred_bsim3_signature_fails_closed_instead_of_mos9() {
    let deck = op_deck(".model nmod NMOS (LEVEL=9 VERSION={bsim_version})", "");
    let message =
        run(&deck).expect_err("deferred BSIM3-shaped LEVEL=9 card must not fall through to MOS9");
    assert!(
        message.contains("NMOD")
            && message.contains("VERSION")
            && message.contains("BSIM_VERSION")
            && message.contains("could not be resolved"),
        "unresolved VERSION should identify its model and missing binding: {message}"
    );
}

#[test]
fn level9_string_bsim3_version_routes_to_bsim3_not_mos9() {
    let deck = op_deck(".model nmod NMOS (LEVEL=9 VERSION=\"3.2.2\")", "");
    let report =
        run_report(&deck).expect("string BSIM3 VERSION metadata should route to native BSIM3");
    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("m1 OP entry");
    assert_eq!(
        entry.device_kind, "BSIM3",
        "LEVEL=9 VERSION=\"3.2.2\" must not silently fall through to MOS9"
    );
}

#[test]
fn hisim_levels_fail_closed_as_named_advanced_models() {
    for (level, family) in [
        (61, "HiSIM2"),
        (68, "HiSIM2"),
        (62, "HiSIM_HV"),
        (73, "HiSIM_HV"),
    ] {
        let deck = op_deck(
            &format!(".model nmod NMOS (LEVEL={level})"),
            ".options allow_simplified_mos=1",
        );
        let message = run(&deck).expect_err("HiSIM-family MOS level must fail closed");
        assert!(
            message.contains(&format!("LEVEL={level}")) && message.contains(family),
            "LEVEL={level} error should identify the unsupported {family} family: {message}"
        );
        assert!(
            message.contains("simplified MOS approximation"),
            "LEVEL={level} must refuse simplified fallback for {family}: {message}"
        );
        assert!(
            !message.contains("allow_simplified_mos"),
            "LEVEL={level} must not suggest or honor simplified MOS fallback: {message}"
        );
    }
}

/// A CMC MOS level whose generated Verilog-A model is compiled into this
/// build routes to it; one whose model is absent fails closed with the
/// codegen diagnostic. Which levels are which depends on the feature set, and
/// a workspace-unified build (the coverage job) carries far more of the
/// catalog than the crate's defaults do, so the expectation is decided per
/// level from the same features that gate the models.
#[test]
fn cmc_mos_levels_fail_closed_as_veriloga_codegen_targets() {
    let generated = [
        (58, cfg!(feature = "veriloga-model-bsimsoi-va")),
        (70, cfg!(feature = "veriloga-model-bsimsoi-va")),
        (107, cfg!(feature = "veriloga-model-bsimcmg107")),
        (111, cfg!(feature = "veriloga-model-bsimcmg111")),
        (70470, cfg!(feature = "veriloga-model-bsimsoi-18c250bc")),
        (10240, cfg!(feature = "veriloga-model-l-utsoi-832ce87d")),
    ];
    for (level, family) in [
        (58, "B4SOI"),
        (70, "B4SOI"),
        (77, "BSIM6"),
        (102, "PSP102"),
        (103, "PSP103"),
        (107, "BSIM-CMG"),
        (109, "BSIM-CMG"),
        (111, "BSIM-CMG"),
        (1031, "PSP103"),
        (2000, "MVS"),
        (2001, "MVS"),
        (70450, "B4SOI"),
        (70470, "B4SOI"),
        (10240, "L-UTSOI"),
    ] {
        if generated
            .iter()
            .any(|(routed, compiled)| *routed == level && *compiled)
        {
            continue;
        }
        let deck = op_deck(
            &format!(".model nmod NMOS (LEVEL={level})"),
            ".options allow_simplified_mos=1",
        );
        let message = run(&deck).expect_err("CMC MOS level must fail closed");

        assert!(
            message.contains(&format!("LEVEL={level}")) && message.contains(family),
            "LEVEL={level} error should identify {family}: {message}"
        );
        assert!(
            message.contains("Verilog-A-to-Rust") && message.contains("codegen"),
            "LEVEL={level} error should describe the codegen path: {message}"
        );
        assert!(
            !message.contains("allow_simplified_mos"),
            "LEVEL={level} must not suggest or use simplified MOS fallback: {message}"
        );
    }
}

/// LEVEL=260 is EKV 2.6, which only the generated `ekv_va` module carries; its
/// junction storage parameters reach it.
#[cfg(feature = "veriloga-model-ekv-va")]
#[test]
fn ekv26_accepts_junction_storage_params() {
    let deck = op_deck(
        ".model nmod NMOS (LEVEL=260 AVTO=0 XD_MJ=0.5 XD_MJSW=0.4 XD_MJSWG=0.3 \
         XD_PB=0.8 XD_PBSW=0.6 XD_PBSWG=0.55 XD_CJ=2e-3 XD_CJSW=3e-10 \
         XD_CJSWG=4e-10 TP_CJ=1e-4 TP_CJSW=2e-4 TP_CJSWG=3e-4 \
         TP_PB=1e-4 TP_PBSW=2e-4 TP_PBSWG=3e-4)",
        "",
    );
    let report = run_report(&deck)
        .unwrap_or_else(|err| panic!("EKV26 junction storage params must run: {err}"));
    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("m1 OP entry");
    assert_eq!(
        entry.device_kind, "ekv_va",
        "LEVEL=260 with junction storage params must route to the generated EKV model"
    );
}

/// A build with `ekv_va` runs a LEVEL=260 card on it; one without refuses it
/// by name. Neither runs it on the simplified MOS approximation, whatever the
/// options say.
#[test]
fn a_level_260_card_never_runs_on_the_simplified_mos_approximation() {
    let deck = op_deck(
        ".model nmod NMOS (LEVEL=260 AVTO=0 VTO=570.6m TCV=1.194m COX=4.379m XJ=22.53n)",
        ".options allow_simplified_mos=1",
    );
    if cfg!(feature = "veriloga-model-ekv-va") {
        let report = run_report(&deck)
            .unwrap_or_else(|err| panic!("a LEVEL=260 card runs on the generated EKV: {err}"));
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
            .expect("m1 OP entry");
        assert_eq!(
            entry.device_kind, "ekv_va",
            "LEVEL=260 must route to the generated EKV model, not simplified MOS"
        );
    } else {
        let message = run(&deck).expect_err("a build without ekv_va must refuse a LEVEL=260 card");
        assert!(
            message.contains("LEVEL=260 (EKV 2.6)"),
            "the refusal names the family: {message}"
        );
        assert!(
            !message.contains("allow_simplified_mos"),
            "the refusal must not offer the simplified MOS escape hatch: {message}"
        );
    }
}

/// The Best dialect reads LEVEL=5, 12, 44 and 55 as LTspice and QSPICE do,
/// as EKV 2.6, and runs them on the generated module, or refuses them by name
/// where the build does not carry it. ngspice keeps LEVEL=5 for its BSIM2 and
/// 55 for its BSIM3-SOI FD.
#[test]
fn the_best_dialect_runs_the_ltspice_and_qspice_ekv_levels_on_ekv26() {
    use rspice_core::engine::SpiceDialect;
    let run_in = |dialect: SpiceDialect, card: &str| {
        let deck = op_deck(card, "");
        let netlist = Netlist::parse(&deck).expect("deck parses");
        Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op_with_report(&netlist)
            .map(|(_, report)| {
                report
                    .entries
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
                    .expect("m1 OP entry")
                    .device_kind
                    .to_string()
            })
            .map_err(|err| err.to_string())
    };
    for level in [5, 12, 44, 55] {
        let card = format!(".model nmod NMOS (LEVEL={level} VTO=0.5 KP=100u GAMMA=0.6 PHI=0.7)");
        let ran = run_in(SpiceDialect::BestAvailable, &card);
        if cfg!(feature = "veriloga-model-ekv-va") {
            assert_eq!(
                ran.as_deref(),
                Ok("ekv_va"),
                "Best LEVEL={level} runs on EKV 2.6"
            );
        } else {
            let message = ran.expect_err("a build without ekv_va refuses the card");
            assert!(
                message.contains(&format!("LEVEL={level} (EKV 2.6)")),
                "the refusal names the family: {message}"
            );
        }
    }
    // QSPICE's capacitance-model selector, CAPOP, on a Best LEVEL=55 card is
    // refused by name: EKV 2.6 has only its own charge model.
    if cfg!(feature = "veriloga-model-ekv-va") {
        let message = run_in(
            SpiceDialect::BestAvailable,
            ".model nmod NMOS (LEVEL=55 VTO=0.5 KP=100u CAPOP=1)",
        )
        .expect_err("EKV 2.6 declares no CAPOP");
        assert!(message.contains("CAPOP"), "{message}");
    }
    for (card, family) in [
        (".model nmod NMOS (LEVEL=55)", "B3SOIFD"),
        (".model nmod NMOS (LEVEL=5 TOX=0.03 VDD=5)", "MOSFET"),
    ] {
        assert_eq!(
            run_in(SpiceDialect::Ngspice, card).as_deref(),
            Ok(family),
            "ngspice `{card}`"
        );
    }
}

#[test]
fn unsupported_mos_levels_reject_even_with_simplified_mos_opt_in() {
    for (level, family) in [(53, "BSIM3v3"), (999, "LEVEL=999")] {
        let deck = op_deck(
            &format!(".model nmod NMOS (LEVEL={level} VTH0=0.5)"),
            ".options allow_simplified_mos=1",
        );
        let message = match run(&deck) {
            Ok(()) => panic!("LEVEL={level} must reject despite opt-in"),
            Err(message) => message,
        };

        assert!(
            message.contains(family) || message.contains(&format!("LEVEL={level}")),
            "unsupported LEVEL={level} error should identify the family/level: {message}"
        );
        assert!(
            message.contains("no native implementation")
                || message.contains("not implemented natively"),
            "unsupported LEVEL={level} error should require native support: {message}"
        );
        assert!(
            !message.contains("allow_simplified_mos"),
            "unsupported LEVEL={level} must not suggest or honor simplified fallback: {message}"
        );
    }
}

/// LEVEL=301 is EKV3, which only the generated `ekv3_rf` module carries. A
/// build with it runs the card; one without refuses it by name. Neither runs
/// it on the simplified MOS approximation, whatever the options say.
#[test]
fn a_level_301_card_never_runs_on_the_simplified_mos_approximation() {
    let deck = op_deck(
        ".model nmod NMOS (LEVEL=301 VTO=0.4 COX=8.58m KP=390u)",
        ".options allow_simplified_mos=1",
    );
    let outcome = run(&deck);
    if cfg!(feature = "veriloga-model-ekv3-rf") {
        outcome.expect("a LEVEL=301 card runs on the generated EKV3");
    } else {
        let message = outcome.expect_err("a build without EKV3 must refuse a LEVEL=301 card");
        assert!(
            message.contains("LEVEL=301 (EKV3)"),
            "the refusal names the family: {message}"
        );
        assert!(
            !message.contains("allow_simplified_mos"),
            "the refusal must not offer the simplified MOS escape hatch: {message}"
        );
    }
}

#[test]
fn classic_mos_geometry_and_series_inputs_fail_closed() {
    for level in [1, 2, 3, 4, 5, 6, 9] {
        for (instance, model, reason) in [
            ("AD=-1", "", "AD"),
            ("AS=-1", "", "AS"),
            ("PD=-1", "", "PD"),
            ("PS=-1", "", "PS"),
            ("NRD=-1", "RSH=100", "NRD"),
            ("NRS=-1", "RSH=100", "NRS"),
            ("", "RD=-1", "RD"),
            ("", "RS=-1", "RS"),
            ("", "RSH=-1", "RSH"),
            ("NRD=1e308 NRS=0", "RSH=1e308", "series resistance"),
            ("NRD=0 NRS=1e308", "RSH=1e308", "series resistance"),
            ("M=1e200", "RD=1e-200", "series resistance"),
            ("M=1e-200", "RS=1e200", "series resistance"),
            ("", "RD=1e-320", "series resistance"),
            ("NRD=1e-200 NRS=0", "RSH=1e-200", "series resistance"),
        ] {
            let netlist = Netlist::parse(&format!(
                "Invalid MOS geometry or series resistance\nVD d 0 2\nVG g 0 1.5\nM1 d g 0 0 mm W=1u L=1u {instance}\n.model mm NMOS(LEVEL={level} TOX=0.03 {model})\n.end\n"
            )).unwrap();
            let error = native_engine(level)
                .build_circuit(&netlist)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("M1") && error.contains("MM") && error.contains(reason),
                "L{level} {instance} {model}: {error}"
            );
        }
    }
}

#[test]
fn classic_mos_series_precedence_matches_explicit_resistor_values() {
    // MOS1/2/3/6/9 select authored RD/RS even when zero (mos1temp.c).
    // RSpice also exposes this override on its legacy BSIM RSH network.
    for level in [1, 2, 3, 4, 5, 6, 9] {
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for (model, reference) in [
                ("RSH=100 RD=0 RS=0", "RD=0 RS=0"),
                ("RSH=100 RD=0", "RD=0 RS=70"),
                ("RSH=100 RS=0", "RD=40 RS=0"),
                ("RSH=100", "RD=40 RS=70"),
                ("RSH=100 RD=20 RS=10", "RD=20 RS=10"),
            ] {
                let make = |series| {
                    Netlist::parse(&format!(
                    "MOS series precedence\nVD d 0 DC {} AC 0.3\nVG g 0 DC {} AC 1\nM1 d g 0 0 mm W=2u L=1u M=2 NF=3 NRD=0.4 NRS=0.7\n.model mm {kind}(LEVEL={level} TOX=0.03 VTO={} VFB=-0.7 PHI=0.6 MUZ=400 MUS=500 VDD=2 MU0=400 MUS0=500 {series})\n.options RELTOL=1e-9 ABSTOL=1e-13 VNTOL=1e-11\n.end\n",
                    p*2.0, p*1.5, p*0.5
                )).unwrap()
                };
                let actual = make(model);
                let expected = make(reference);
                let engine = native_engine(level).resolved_for_netlist(&actual);
                let a = engine.build_circuit(&actual).unwrap();
                let e = engine.build_circuit(&expected).unwrap();
                assert_eq!(
                    a.node_names_sorted(),
                    e.node_names_sorted(),
                    "L{level} {model}"
                );
                let a = engine.run_dc_op(&actual).unwrap();
                let e = engine.run_dc_op(&expected).unwrap();
                for (a, e) in a.branch_currents.iter().zip(&e.branch_currents) {
                    assert!(
                        (a - e).abs() < 1e-14 + e.abs() * 1e-10,
                        "L{level} {kind} {model} DC: {a} vs {e}"
                    );
                }
                let a = engine.run_ac(&actual, &[1e6]).unwrap();
                let e = engine.run_ac(&expected, &[1e6]).unwrap();
                for (a, e) in a[0].currents.iter().zip(&e[0].currents) {
                    assert!(
                        (a - e).norm() < 1e-14 + e.norm() * 1e-10,
                        "L{level} {kind} {model} AC: {a} vs {e}"
                    );
                }
            }
        }
    }
}

#[test]
fn xyce_mos2_without_fast_surface_states_cuts_off_at_von() {
    use rspice_core::config::SpiceDialect;
    // A CircuitSim90 voter25 enhancement device at 125 C, biased between
    // VBIN and VON with NFS=0. Xyce cuts its channel off at VON
    // (N_DEV_MOSFET2.C:2183-2190), so only the linearized reverse junctions
    // conduct and the operating point converges. Cut off at VBIN instead,
    // as ngspice does, the strong-inversion equations run in the window
    // and the Newton solve never settled. Xyce 7.10, .dc VG 3.17 3.17 1:
    // I(VD) = -1.462355296130e-07 A, I(VS) = -7.699808687366e-08 A, whose
    // ratio is Vdb/Vsb: no channel current. Both currents sit 3.56e-4 under
    // Xyce's, which is the junctions' IS(T)/vt at 125 C under the SI k/q
    // rather than Xyce's CONSTKoverQ (1.3806226e-23/1.6021918e-19).
    let netlist = Netlist::parse(
        "MOS2 cutoff between VBIN and VON
VD d 0 5.309247
VG g 0 3.17
VS s 0 2.795503
M1 d g s 0 NENH L=2u W=3u
.MODEL NENH NMOS LEVEL=2 VTO=0.9 PB=0.8 CGSO=2.1e-10 CGDO=2.1e-10 RSH=38 CJ=2.15e-4
+ MJ=0.76 CJSW=5.4e-10 MJSW=0.3 TOX=4.3e-8 NSUB=1e16 TPG=1 XJ=1.5e-7 LD=5e-8 UO=620
+ UCRIT=6.2e4 UEXP=0.125 VMAX=5.1e4 NEFF=4 DELTA=1.4
.options device temp=125
.end
",
    )
    .unwrap();
    let engine = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        classic_mos_model: ClassicMosModel::Xyce,
        numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
        ..Default::default()
    });
    let op = engine
        .run_dc_op(&netlist)
        .expect("the Xyce MOS2 operating point converges");
    let drain = op.branch_current_named("VD").expect("drain source current");
    let source = op
        .branch_current_named("VS")
        .expect("source source current");
    let bias_ratio = 5.309247 / 2.795503;
    assert!(
        (drain / source - bias_ratio).abs() <= 1.0e-9 * bias_ratio,
        "the channel conducts: I(VD)/I(VS) = {} against Vdb/Vsb = {bias_ratio}",
        drain / source
    );
    for (name, current, xyce) in [
        ("VD", drain, -1.462355296130e-07),
        ("VS", source, -7.699808687366e-08),
    ] {
        assert!(
            (current - xyce).abs() <= 4.0e-4 * xyce.abs(),
            "I({name}) = {current:e} against Xyce's {xyce:e}"
        );
    }
}

#[test]
fn level2_channel_cutoff_is_native_unless_the_spice3_model_is_requested() {
    use rspice_core::config::SpiceDialect;
    // A CircuitSim90 voter enhancement device at 125 C with NFS=0, at
    // VGS = 0.2 V: above VBIN (0.13 V), below VON (0.41 V). QSPICE and
    // LTspice cut the channel off up to VON, as Xyce does, and carry only
    // the drain junction's reverse current: QSPICE -8.936215e-10 A, LTspice
    // -8.936126e-10 A. ngspice-46 cuts off at VBIN (mos2load.c:676) and
    // runs the strong-inversion equations with a negative overdrive there:
    // -1.81008e-6 A, flowing backwards and falling as the gate rises, until
    // it vanishes at VON.
    let netlist = Netlist::parse(
        "MOS2 between VBIN and VON
VG g 0 0.2
VA a 0 0.1
M1 a g 0 0 NENH L=2u W=7u
.MODEL NENH NMOS LEVEL=2 VTO=0.6 PB=0.7 CJ=1.75e-4 MJ=0.65 CJSW=4e-10 MJSW=0.3
+ TOX=3.5e-8 NSUB=7e15 XJ=2e-7 LD=2.5e-7 UO=700 UCRIT=7e4 UEXP=0.13 VMAX=5e4
+ NEFF=3 DELTA=1.5
.TEMP 125
.end
",
    )
    .unwrap();
    let drain = |config: SimulationConfig| {
        let dialect = config.spice_dialect;
        Engine::new(config)
            .run_dc_op(&netlist)
            .unwrap_or_else(|err| panic!("{dialect:?}: {err}"))
            .branch_current_named("VA")
            .expect("drain source current")
    };
    let default = drain(SimulationConfig::default());
    assert!(
        (default + 8.936e-10).abs() <= 1.0e-3 * 8.936e-10,
        "I(VA) = {default:e}, QSPICE and LTspice -8.936e-10"
    );
    // All dimensions are explicit and the deck uses no sheet resistance.
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let current = drain(SimulationConfig::default().with_spice_dialect(dialect));
        assert_eq!(current.to_bits(), default.to_bits(), "{dialect:?}");
    }
    let ngspice = drain(SimulationConfig {
        classic_mos_model: ClassicMosModel::Spice3,
        ..Default::default()
    });
    assert!(
        (ngspice + 1.81008e-6).abs() <= 1.0e-4 * 1.81008e-6,
        "I(VA) = {ngspice:e}, ngspice-46 -1.81008e-6"
    );
}

#[test]
fn classic_mos_series_zero_retains_xyce_sheet_resistance() {
    use rspice_core::config::SpiceDialect;
    for level in [1, 2, 3, 6] {
        let make = |model| {
            Netlist::parse(&format!(
            "Xyce MOS series precedence\nVD d 0 DC 2 AC 0.3\nVG g 0 DC 1.5 AC 1\nM1 d g 0 0 mm W=2u L=1u M=2 NRD=0.4 NRS=0.7\n.model mm NMOS(LEVEL={level} VTO=0.5 {model})\n.end\n"
        )).unwrap()
        };
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let actual = make("RD=0 RS=0 RSH=100");
        let expected = make("RD=40 RS=70");
        let a = engine.run_dc_op(&actual).unwrap();
        let e = engine.run_dc_op(&expected).unwrap();
        assert_eq!(a.node_names, e.node_names);
        for (a, e) in a.branch_currents.iter().zip(&e.branch_currents) {
            assert!(
                (a - e).abs() < 1e-14 + e.abs() * 1e-10,
                "L{level}: {a} vs {e}"
            );
        }
    }
}

// Independent square-root primitive for the Berkeley MJ=MJSW=1/2 fixture.
fn legacy_bsim_junction_reference(voltage: f64, capacitance: f64, potential: f64) -> (f64, f64) {
    if voltage < 0.0 {
        let root = (1.0 - voltage / potential).sqrt();
        (
            2.0 * capacitance * voltage / (1.0 + root),
            capacitance / root,
        )
    } else {
        (
            capacitance * voltage * (1.0 + 0.25 * voltage / potential),
            capacitance * (1.0 + 0.5 * voltage / potential),
        )
    }
}

#[test]
fn legacy_bsim_junction_ac_matches_independent_bottom_and_sidewall_laws() {
    let omega = 2.0 * std::f64::consts::PI * 1e3;
    for level in [4, 5] {
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for temperature in [27, 85] {
                for (pb, pbsw) in [(0.8_f64, 0.2_f64), (0.2, 2.0), (0.0, -1.0)] {
                    for bias in [-2.0, -0.5, 0.0, 0.05, 0.2] {
                        let make = |caps| {
                            Netlist::parse(&format!(
                            "Legacy BSIM junction AC\nVD d 0 {}\nVS s 0 0\nVG g 0 {}\nVB b 0 DC {} AC 1\nM1 d g s b mm W=1u L=1u M=2.5 NF=2 AD=2p AS=3p PD=4u PS=5u\n.model mm {kind}(LEVEL={level} TOX=0.03 PHI=0.6 PB={pb} PBSW={pbsw} MJ=0.5 MJSW=0.5 {caps})\n.options TEMP={temperature}\n.end\n",
                            p*0.15, -p*0.8, p*bias
                        )).unwrap()
                        };
                        let netlist = make("CJ=1k CJSW=1m");
                        let engine = native_engine(level).resolved_for_netlist(&netlist);
                        let actual = engine.run_ac(&netlist, &[1e3]).unwrap();
                        let baseline = engine.run_ac(&make("CJ=0 CJSW=0"), &[1e3]).unwrap();
                        for (source, voltage, bottom, sidewall) in [
                            ("VD", bias - 0.15, 10e-9, 20e-9),
                            ("VS", bias, 15e-9, 25e-9),
                        ] {
                            let expected =
                                legacy_bsim_junction_reference(voltage, bottom, pb.max(0.1)).1
                                    + legacy_bsim_junction_reference(
                                        voltage,
                                        sidewall,
                                        pbsw.max(0.1),
                                    )
                                    .1;
                            let index = actual[0]
                                .branch_names
                                .iter()
                                .position(|n| n.eq_ignore_ascii_case(source))
                                .unwrap();
                            let delta = actual[0].currents[index] - baseline[0].currents[index];
                            assert!(
                                (delta.im / omega - expected).abs() < expected * 1e-9,
                                "L{level} {kind} T={temperature} PB={pb} PBSW={pbsw} V={bias} {source}: {delta} expected C={expected}"
                            );
                            assert!(delta.re.abs() < 1e-12);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn legacy_bsim_junction_transient_integrates_charge_and_reports_terminal_currents() {
    use rspice_core::numerics::integration::IntegrationMethod;
    for level in [4, 5] {
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for method in [
                IntegrationMethod::BackwardEuler,
                IntegrationMethod::Trapezoidal,
                IntegrationMethod::Gear2,
            ] {
                let make = |caps| {
                    Netlist::parse(&format!(
                    "Legacy BSIM junction transient\nVD d 0 {}\nVS s 0 0\nVG g 0 {}\nVB b 0 DC {} PWL(0 {} 1u {})\nM1 d g s b mm W=1u L=1u M=2.5 NF=2 AD=2p AS=3p PD=4u PS=5u\n.model mm {kind}(LEVEL={level} TOX=0.03 PHI=0.6 PB=0.8 PBSW=0.2 MJ=0.5 MJSW=0.5 {caps})\n.options RELTOL=1e-9 ABSTOL=1e-13 VNTOL=1e-11\n.print tran ID(M1) IS(M1) IB(M1) I(VD) I(VS) I(VB)\n.end\n",
                    p*0.15, -p*0.8, -p*0.4, -p*0.4, p*0.2
                )).unwrap()
                };
                let engine = Engine::new(native_config(
                    level,
                    SimulationConfig {
                        integration_method: method,
                        // The prescribed grid isolates companion equations. Permit
                        // order promotion after the two startup intervals while
                        // retaining strict Newton tolerances on the deck.
                        transient_trtol: Some(1e12),
                        locked_time_grid: Some(std::sync::Arc::new(vec![
                            0.0, 0.2e-6, 0.4e-6, 0.6e-6, 0.8e-6, 1e-6,
                        ])),
                        ..Default::default()
                    },
                ));
                let actual = engine
                    .run_tran(&make("CJ=1k CJSW=1m"), 1e-6, 0.2e-6)
                    .unwrap();
                let baseline = engine.run_tran(&make("CJ=0 CJSW=0"), 1e-6, 0.2e-6).unwrap();
                assert_eq!(actual.time, baseline.time);
                let mut expected_body = vec![0.0; actual.time.len()];
                for (source, report, offset, bottom, sidewall) in [
                    ("VD", "ID", 0.15, 10e-9, 20e-9),
                    ("VS", "IS", 0.0, 15e-9, 25e-9),
                ] {
                    let charge = |t| {
                        let v = -0.4 + 0.6 * t / 1e-6 - offset;
                        legacy_bsim_junction_reference(v, bottom, 0.8).0
                            + legacy_bsim_junction_reference(v, sidewall, 0.2).0
                    };
                    let mut previous_charge = charge(0.0);
                    let mut older_charge = previous_charge;
                    let mut previous_current = 0.0;
                    let wave = actual.try_branch_current_waveform_named(source).unwrap();
                    let base = baseline.try_branch_current_waveform_named(source).unwrap();
                    let terminal = actual.try_device_op_waveform_named("M1", report).unwrap();
                    for (index, &time) in actual.time.iter().enumerate().skip(1) {
                        let dt = time - actual.time[index - 1];
                        let q = charge(time);
                        let current = match method {
                            IntegrationMethod::BackwardEuler => (q - previous_charge) / dt,
                            // Native trapezoidal startup needs two accepted
                            // intervals before promoting to order two.
                            IntegrationMethod::Trapezoidal if index <= 2 => {
                                (q - previous_charge) / dt
                            }
                            IntegrationMethod::Trapezoidal => {
                                2.0 * (q - previous_charge) / dt - previous_current
                            }
                            // The first interval has no older charge.
                            IntegrationMethod::Gear2 if index == 1 => (q - previous_charge) / dt,
                            IntegrationMethod::Gear2 => {
                                (1.5 * q - 2.0 * previous_charge + 0.5 * older_charge) / dt
                            }
                            IntegrationMethod::TrapGear => {
                                unreachable!("fixture enumerates fixed methods")
                            }
                        };
                        let expected = p * current;
                        assert!(
                            (wave[index] - base[index] - expected).abs()
                                < 1e-11 + expected.abs() * 1e-8,
                            "L{level} {kind} {method:?} {source} t={time}: {} vs {expected}",
                            wave[index] - base[index]
                        );
                        assert!((terminal[index] + wave[index]).abs() < 1e-11);
                        expected_body[index] -= expected;
                        older_charge = previous_charge;
                        previous_charge = q;
                        previous_current = current;
                    }
                }
                let body = actual.try_branch_current_waveform_named("VB").unwrap();
                let baseline_body = baseline.try_branch_current_waveform_named("VB").unwrap();
                let report = actual.try_device_op_waveform_named("M1", "IB").unwrap();
                for index in 1..actual.time.len() {
                    assert!(
                        (body[index] - baseline_body[index] - expected_body[index]).abs() < 1e-10
                    );
                    assert!((report[index] + body[index]).abs() < 1e-10);
                }
                assert_eq!(engine.convergence_quality().force_accepted_points, 0);
            }
        }
    }
}

#[test]
fn legacy_bsim_invalid_body_parameters_fail_before_analysis() {
    for level in [4, 5] {
        for param in ["JS", "CJ", "CJSW", "MJ", "MJSW", "CBD", "CBS"] {
            let netlist = Netlist::parse(&format!(
                "Invalid legacy BSIM body parameter\nVD d 0 1\nVG g 0 1.5\nM1 d g 0 0 mm W=1u L=1u\n.model mm NMOS(LEVEL={level} TOX=0.03 {param}=-1)\n.end\n"
            )).unwrap();
            let error = native_engine(level)
                .build_circuit(&netlist)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("M1") && error.contains("MM") && error.contains(param),
                "{error}"
            );
        }
    }
}

#[test]
fn legacy_bsim_transient_preserves_charge_when_c_phi_overflows() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::numerics::integration::IntegrationMethod;
    for (kind, p, level) in [
        ("NMOS", 1.0, 4),
        ("PMOS", -1.0, 4),
        ("NMOS", 1.0, 5),
        ("PMOS", -1.0, 5),
    ] {
        // C*Phi overflows, but Q=C*V and the companion conductance C/dt
        // are representable. A round trip also checks accepted charge history.
        let deck = Netlist::parse(&format!(
            "Junction range\nVx x 0 DC 0 PWL(0 0 1e12 {} 2e12 0)\nM1 0 0 0 x jm W=1u L=1u PS=1\n.model jm {kind}(LEVEL={level} TOX=0.03 CJSW=3e12 PBSW=1e300 MJSW=0.5)\n.print tran V(x) I(Vx) IB(M1)\n.end\n", -0.5 * p
        )).unwrap();
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Ngspice,
            integration_method: IntegrationMethod::BackwardEuler,
            locked_time_grid: Some(std::sync::Arc::new(vec![0.0, 1e12, 2e12])),
            ..Default::default()
        });
        let result = engine.run_tran(&deck, 2e12, 1e12).unwrap();
        assert_eq!(result.time, [0.0, 1e12, 2e12]);
        let current = result.try_branch_current_waveform_named("Vx").unwrap();
        let report = result.try_device_op_waveform_named("M1", "IB").unwrap();
        assert_eq!(current.len(), result.time.len());
        assert_eq!(report.len(), result.time.len());
        for (i, expected) in [(1, 1.5 * p), (2, -1.5 * p)] {
            assert!(
                (current[i] - expected).abs() < 1e-9,
                "{kind}: {} vs {expected}",
                current[i]
            );
            assert!((report[i] + current[i]).abs() < 1e-9);
        }
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}

#[test]
fn classic_mos_ac_and_op_follow_independent_meyer_references() {
    // Ngspice 46: physical VON/VDSAT and AC gate-drive lead currents / omega.
    // MOS6 has no AC callback there; its capacitances below apply DEVqmeyer
    // to the independently measured MOS6 onset and saturation voltage.
    let biases = [
        (1.0, -0.2, 0.1, 0.0),
        (1.0, 0.55, 0.01, 0.2),
        (1.0, 0.9, 0.01, 0.2),
        (1.0, 1.4, 0.1, 0.2),
        (1.0, 1.4, 2.0, -0.5),
        (1.0, 1.2, -0.2, -0.2),
        (-0.3, 0.2, 0.1, 0.2),
        (1.0, 1.4, 0.1, 1.3),
    ];
    // [VON, VDSAT, Cgs, Cgd, Cgb], including explicit unequal overlaps.
    let references = [
        (1, 0, [1.0, 0.0, 6e-16, 9e-16, 4.623772559627999e-15]),
        (
            1,
            1,
            [
                0.9483602220505678,
                0.0,
                6e-16,
                9e-16,
                3.2311902616340984e-15,
            ],
        ),
        (
            1,
            2,
            [
                0.9483602220505678,
                0.0,
                2.591339943499157e-15,
                2.312041050844856e-15,
                8.139896018510994e-16,
            ],
        ),
        (
            1,
            3,
            [
                0.9483602220505678,
                0.45163977794943233,
                2.833135420268339e-15,
                2.789230858093746e-15,
                4.8e-16,
            ],
        ),
        (
            1,
            4,
            [
                1.1096848715714673,
                0.2903151284285328,
                3.3625150397519996e-15,
                9e-16,
                4.8e-16,
            ],
        ),
        (
            1,
            5,
            [
                1.0,
                0.40000000000000013,
                2.13473057764e-15,
                3.3555689242239995e-15,
                4.8e-16,
            ],
        ),
        (
            1,
            6,
            [
                -0.3516397779494323,
                0.5516397779494323,
                2.8026993110724675e-15,
                2.827350827839698e-15,
                4.8e-16,
            ],
        ),
        (
            1,
            7,
            [
                0.6901613323034066,
                0.7098386676965935,
                2.772586983779021e-15,
                2.863254371506118e-15,
                4.8e-16,
            ],
        ),
        (2, 0, [1.0, 0.0, 6e-16, 9e-16, 4.623772559627999e-15]),
        (
            2,
            1,
            [
                0.9557373331862009,
                0.0,
                6e-16,
                9e-16,
                3.2821387127893695e-15,
            ],
        ),
        (
            2,
            2,
            [
                0.9557373331862009,
                0.0,
                2.5329615098837426e-15,
                2.2706454342811986e-15,
                8.649380530063705e-16,
            ],
        ),
        (
            2,
            3,
            [
                0.9557373331862009,
                0.360916545591129,
                2.876152371827154e-15,
                2.731898909133527e-15,
                4.8e-16,
            ],
        ),
        (
            2,
            4,
            [
                1.1096848715714673,
                0.24580357063809033,
                3.3625150397519996e-15,
                9e-16,
                4.8e-16,
            ],
        ),
        (
            2,
            5,
            [
                1.0,
                0.3251084375291823,
                1.922000671714375e-15,
                3.449193694807468e-15,
                4.8e-16,
            ],
        ),
        (
            2,
            6,
            [
                -0.3442626668137992,
                0.4426539331276963,
                2.8365750445372287e-15,
                2.784800261874656e-15,
                4.8e-16,
            ],
        ),
        (
            2,
            7,
            [
                0.8388838927977714,
                0.7005403651849837,
                2.773968827627156e-15,
                2.8616441827938974e-15,
                4.8e-16,
            ],
        ),
        (6, 0, [0.997, 0.0, 6e-16, 9e-16, 4.623772559627999e-15]),
        (
            6,
            1,
            [
                0.9280602220505678,
                0.0,
                6e-16,
                9e-16,
                3.0909926233666853e-15,
            ],
        ),
        (
            6,
            2,
            [
                0.9280602220505678,
                0.0,
                2.7519830706805677e-15,
                2.4259516319371304e-15,
                6.737919635836856e-16,
            ],
        ),
        (
            6,
            3,
            [
                0.9253602220505678,
                0.32713495030723677,
                2.898609035545466e-15,
                2.7002029274942396e-15,
                4.8e-16,
            ],
        ),
        (
            6,
            4,
            [
                1.0996848715714673,
                0.18887854975421942,
                3.3625150397519993e-15,
                9e-16,
                4.8e-16,
            ],
        ),
        (
            6,
            5,
            [
                0.994,
                0.27121969752250935,
                1.6295904537134215e-15,
                3.543023417166021e-15,
                4.8e-16,
            ],
        ),
        (
            6,
            6,
            [
                -0.3746397779494323,
                0.4114952341958265,
                2.849721765438642e-15,
                2.7676261278713278e-15,
                4.8e-16,
            ],
        ),
        (
            6,
            7,
            [
                0.5571613323034066,
                0.6516033813312232,
                2.7819137955989517e-15,
                2.8523177589510917e-15,
                4.8e-16,
            ],
        ),
    ];
    for (level, case, reference) in references {
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            let (vto, vg, vd, vb) = biases[case];
            let extra = if level == 6 {
                "KC=100u KV=.8 NV=1.2 GAMMA1=.1 SIGMA=.03"
            } else {
                "KP=100u"
            };
            let deck = Netlist::parse(&format!(
                "Meyer reference\nVD d 0 {}\nVS s 0 0\nVG g 0 {} AC 1\nVB b 0 {}\nM1 d g s b mm W=2u L=1u M=1.5\n.model mm {kind}(LEVEL={level} VTO={} {extra} GAMMA=.4 PHI=.6 TOX=20n LD=.1u IS=0 CGSO=2e-10 CGDO=3e-10 CGBO=4e-10)\n.options GMIN=0\n.end\n",
                p*vd,p*vg,p*vb,p*vto)).unwrap();
            let engine = Engine::default();
            let (_, report) = engine.run_dc_op_with_report(&deck).unwrap();
            let entry = report
                .entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case("M1"))
                .unwrap();
            for (name, expected) in [("vth", p * reference[0]), ("vdsat", p * reference[1])] {
                let actual = entry.params.iter().find(|(key, _)| *key == name).unwrap().1;
                assert!(
                    (actual - expected).abs() < 2e-9,
                    "L{level} {kind} case {case} {name}: {actual} vs {expected}"
                );
            }
            if level == 2 && case == 6 {
                // Independently measured -I(VD), including the depletion PMOS.
                let current = entry.params.iter().find(|(key, _)| *key == "id").unwrap().1;
                assert!((current - p * 2.120_703_382_256_14e-5).abs() < 2e-13);
            }
            let ac = engine.run_ac(&deck, &[1e6]).unwrap();
            for (source, expected) in ["VS", "VD", "VB", "VG"].into_iter().zip([
                reference[2],
                reference[3],
                reference[4],
                -reference[2] - reference[3] - reference[4],
            ]) {
                let index = ac[0]
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(source))
                    .unwrap();
                let actual = ac[0].currents[index].im / (2.0 * std::f64::consts::PI * 1e6);
                assert!(
                    (actual - expected).abs() < 2e-23,
                    "L{level} {kind} case {case} {source}: {actual:e} vs {expected:e}"
                );
            }
        }
    }
}

#[test]
fn mos1_transient_weak_inversion_charge_uses_the_continued_body_threshold() {
    use rspice_core::numerics::integration::IntegrationMethod;
    let oxide = 3.9 * 8.854_214_871e-12 / 20e-9 * 2e-6 * 0.8e-6 * 1.5;
    for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
        for vto in [-0.3, 1.0] {
            // Forward body bias .2 V gives a threshold shift -gamma*Vbs/(2*sqrt(phi)).
            let von = vto - 0.4 * 0.2 / (2.0 * 0.6_f64.sqrt());
            let start = von - 0.25;
            let deck=Netlist::parse(&format!(
                "Meyer ramp charge\nVD d 0 0\nVS s 0 0\nVB b 0 {}\nVG g 0 DC {} PWL(0 {} 1u {})\nM1 d g s b mm W=2u L=1u M=1.5\n.model mm {kind}(LEVEL=1 VTO={} KP=100u GAMMA=.4 PHI=.6 TOX=20n LD=.1u IS=0)\n.options GMIN=0\n.end\n",p*0.2,p*start,p*start,p*(start+0.1),p*vto)).unwrap();
            let mut config = SimulationConfig {
                integration_method: IntegrationMethod::BackwardEuler,
                locked_time_grid: Some(std::sync::Arc::new(vec![
                    0.0, 0.2e-6, 0.4e-6, 0.6e-6, 0.8e-6, 1e-6,
                ])),
                ..Default::default()
            };
            config.convergence_config.gmin_target = 0.0;
            config.convergence_config.junction_gmin_target = 0.0;
            let engine = Engine::new(config);
            let result = engine.run_tran(&deck, 1e-6, 0.2e-6).unwrap();
            let gate = result.try_branch_current_waveform_named("VG").unwrap();
            // Gate-only motion at zero VDS integrates Cg=Cox*(1+overdrive/phi).
            for (i, &current) in gate.iter().enumerate().skip(1) {
                let mean_time = 0.5 * (result.time[i - 1] + result.time[i]);
                let expected = -p * oxide * (1.0 + (-0.25 + 1e5 * mean_time) / 0.6) * 1e5;
                assert!(
                    (current - expected).abs() < 1e-19,
                    "{kind} VTO={vto} t={}: {} vs {expected}",
                    result.time[i],
                    current
                );
            }
            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
        }
    }
}

#[test]
fn bsim_doping_concentrations_are_converted_before_binning() {
    use rspice_core::engine::SpiceDialect;
    let current = |dialect, level, doping| {
        let (oxide, body) = match level {
            54 => ("TOXE=8n", ""),
            55..=57 => ("TOX=8n", "0"),
            _ => ("TOX=8n", ""),
        };
        let net = Netlist::parse(&format!(
            "* Doping units\n.options temp=87\nVd d 0 1\nVg g 0 1.1\nVb b 0 -.15\n\
             M1 d g 0 b {body} mx W=10u L=1u\n\
             .model mx NMOS(level={level} {oxide} VTH0=.45 {doping})\n.end"
        ))
        .unwrap();
        Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&net)
            .unwrap()
            .branch_current_named("Vd")
            .unwrap()
    };
    for (level, cm, si) in [
        (
            49,
            "NCH=2e17 LNCH=1e17 NGATE=2e19",
            "NCH=2e23 LNCH=1e23 NGATE=2e25",
        ),
        (
            54,
            "NDEP=2e17 LNDEP=1e17 NSD=2e20 WNGATE=2e20",
            "NDEP=2e23 LNDEP=1e23 NSD=2e26 WNGATE=2e26",
        ),
        (56, "NCH=3e17 NGATE=2e19", "NCH=3e23 NGATE=2e25"),
    ] {
        let expected = current(SpiceDialect::Ngspice, level, cm);
        let measured = current(SpiceDialect::Ngspice, level, si);
        assert!(
            (measured - expected).abs() < 1e-8 * expected.abs(),
            "{level}: {measured} vs {expected}"
        );
    }
    // Xyce 7.10 takes the concentration literally. ngspice 46, LT and Q agree on the converted current.
    assert!(current(SpiceDialect::Xyce, 54, "NDEP=3e23").abs() < 1e-9);
    assert!((current(SpiceDialect::BestAvailable, 54, "NDEP=3e23") + 7.40466e-5).abs() < 1e-10);
}

#[test]
fn bsim_diffusion_resistors_validate_the_scaled_path() {
    use rspice_core::engine::SpiceDialect;
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    for level in [49, 54, 55, 56, 57] {
        let build = |squares: &str, copies: &str| {
            let net = Netlist::parse(&format!(
                "* sheet resistance\nVd d 0 1\nVg g 0 1.1\n\
                 M1 d g 0 0 mx W=10u L=1u NRD={squares} NRS=0 M={copies}\n\
                 .model mx NMOS(level={level} RSH=20)\n.end\n"
            ))
            .unwrap();
            engine.build_circuit(&net)
        };
        for invalid in ["1.7e308", "1e-320"] {
            assert!(build(invalid, "1").is_err(), "level {level}, {invalid}");
        }
        for factor in ["2", "1.7e308", "1e-309", "1e-320"] {
            let circuit = build(factor, factor).unwrap();
            let r = circuit.resistor_storage();
            let i = r
                .names
                .iter()
                .position(|s| s.eq_ignore_ascii_case("m1.__rd"))
                .unwrap();
            assert!(
                (r.conductances[i] - 0.05).abs() < 1e-14,
                "level {level}, {factor}"
            );
        }
    }
    // ACM=1 also adds (LD / W) RD and RDC before scaling by M.
    for (model, instance, expected) in [
        (
            "RSH=20 LD=1u RD=1e308 RDC=1e307",
            "NRD=1e308 M=1e307",
            202.0,
        ),
        ("RSH=1e308 RDC=1e308", "NRD=1 M=1e308", 2.0),
        ("RSH=1e-310 RDC=1e-310", "NRD=1 M=1e-310", 2.0),
    ] {
        let net = Netlist::parse(&format!(
            "* scaled ACM\nVd d 0 1\nVg g 0 1\nM1 d g 0 0 mx W=10u L=1u {instance}\n\
             .model mx NMOS(level=49 ACM=1 {model})\n.end\n"
        ))
        .unwrap();
        let circuit = engine.build_circuit(&net).unwrap();
        assert!((circuit.resistor_storage().conductances[0] * expected - 1.0).abs() < 1e-13);
    }
}

#[test]
fn bsim_checks_effective_channel_diffusion_and_gate_dimensions() {
    use rspice_core::engine::SpiceDialect;
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    let build = |level, model| {
        let net = Netlist::parse(&format!(
            "* dimensions\nVd d 0 1\nVg g 0 1.1\nM1 d g 0 0 mx W=10u L=1u\n\
             .model mx NMOS(level={level} {model})\n.end\n"
        ))
        .unwrap();
        engine.build_circuit(&net)
    };
    for level in [49, 54, 55, 56, 57] {
        assert!(build(level, "LINT=-1e308").is_err(), "level {level}");
    }
    assert!(build(49, "ACM=1 WMLT=0 RDC=2k").is_err());
    assert!(build(49, "ACM=1 WMLT=0 XW=1u RDC=2k").is_ok());
    assert!(build(54, "RGATEMOD=1 RSHG=200 XGL=1u").is_err());
    assert!(build(54, "RGATEMOD=1 RSHG=200 XGL=1u XL=.1u").is_ok());
    assert!(build(54, "RGATEMOD=1 RSHG=1e308").is_err());
}

#[test]
fn bsim_rejects_invalid_junctions_before_evaluating_diode_anchors() {
    for (model, problem) in [
        ("level=49 NJ=.01", "saturation current"),
        ("level=49 NJ=0", "NJ"),
        ("level=54 XTIS=2500", "saturation current"),
        ("level=54 XTID=2500 DIOMOD=2", "saturation current"),
    ] {
        let net = Netlist::parse(&format!(
            "* junctions\n.options temp=127\nVd d 0 1\nVg g 0 1.1\n\
             M1 d g 0 0 mx W=10u L=1u AD=1p AS=1p\n.model mx NMOS({model})\n.end\n"
        ))
        .unwrap();
        let error = Engine::default().run_dc_op(&net).unwrap_err().to_string();
        assert!(
            error.contains("BSIM") && error.contains(problem),
            "{model}: {error}"
        );
    }
}

#[test]
fn xyce_bsim_temperature_is_local_to_each_instance() {
    use rspice_core::{NoAbort, engine::SpiceDialect};
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    for (level, oxide, body) in [
        (9, "TOX=8n", ""),
        (49, "TOX=8n", ""),
        (14, "TOXE=8n", ""),
        (54, "TOXE=8n TNOIMOD=2", ""),
        (10, "TOX=8n", "0"),
    ] {
        let probe = |ambient: f64, local: &str| {
            let (nominal, model) = if local.is_empty() {
                (35, "")
            } else {
                (20, "TNOM=35")
            };
            // The cooler peer must not seed the hot instance's size or temperature cache.
            let net = Netlist::parse(&format!(
                "* Shared card\n.options temp={ambient} tnom={nominal}\nVd rail 0 1\nRd rail d 100 noiseless\n\
                 Vg g 0 PWL(0 1.2 1n 1.21) AC 1\nVb b 0 -.2\n\
                 M0 rail g 0 b {body} mx W=10u L=1u TEMP=27\n\
                 M1 d g 0 b {body} mx W=10u L=1u NRD=1 NRS=1 {local}\n\
                 .model mx NMOS(level={level} {oxide} VTH0=.5 RSH=8 {model})\n.end"
            )).unwrap();
            let dc = engine
                .run_dc_op(&net)
                .unwrap()
                .try_voltage_named("d")
                .unwrap();
            let ac = &engine.run_ac(&net, &[1e9]).unwrap()[0];
            let tran = engine.run_tran(&net, 2e-9, 1e-10).unwrap();
            let end = *tran
                .try_branch_current_waveform_named("Vd")
                .unwrap()
                .last()
                .unwrap();
            let noise = if level == 10 {
                0.0 // SOI noise is explicitly unsupported.
            } else {
                engine
                    .run_noise_named_with_input_source_and_abort(
                        &net,
                        "d",
                        None,
                        "Vg",
                        &[1e9],
                        ambient + 273.15,
                        &NoAbort,
                    )
                    .unwrap()[0]
                    .input_referred_density
            };
            [dc, ac.currents[0].norm(), end, noise]
        };
        let hot = probe(87.0, "");
        assert!((hot[0] - probe(27.0, "")[0]).abs() > 1e-4);
        assert!(level == 10 || hot[3] > 0.0);
        for local in ["TEMP=87 DTEMP=15", "DTEMP=60"] {
            let got = probe(27.0, local);
            for (x, y) in got.into_iter().zip(hot) {
                assert!(
                    (x - y).abs() <= y.abs() * 1e-7,
                    "level {level} {local}: {x} vs {y}"
                );
            }
        }
    }
}

/// QSPICE runs a BSIM4 card with `WW=2` and says `Ignoring unknown instance
/// parameter "WW" of device M1.` Every native MOS family reports a name its
/// build does not read and builds on without it, and says nothing of a name
/// it does read.
#[test]
fn every_native_mos_family_names_an_unknown_instance_parameter_and_builds() {
    let families = [
        ("BSIM3", ".model m nmos level=49 version=3.3", "nrd=2", 49),
        ("BSIM4", ".model m nmos level=54", "nrs=2", 54),
        ("B3SOI", ".model m nmos level=55", "nrb=2", 55),
        ("VDMOS", ".model m vdmos vto=2 kp=1", "as=1p", 18),
    ];
    for (family, card, known, level) in families {
        let device = format!("{family}x");
        let deck = format!(
            "* {family}\nvd d 0 1\nvg g 0 1\nm{device} d g 0 0 m w=1u l=1u {known} wwq=2\n{card}\n.end\n"
        );
        let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{family}: {error}"));
        let (built, warnings) = log_capture::lines_logged(log::LevelFilter::Warn, || {
            native_engine(level).build_circuit(&netlist)
        });
        built.unwrap_or_else(|error| panic!("{family}: {error}"));
        let known_name = known.split('=').next().unwrap().to_ascii_uppercase();
        let about_device = |param: &str| {
            let line =
                format!("Ignoring unknown instance parameter \"{param}\" of device m{device}.");
            warnings
                .iter()
                .filter(|message| message.eq_ignore_ascii_case(&line))
                .count()
        };
        assert_eq!(about_device("WWQ"), 1, "{family}: {warnings:?}");
        assert_eq!(about_device(&known_name), 0, "{family}: {warnings:?}");
    }
}

/// Xyce's `DEVICE VOLTLIM=0` drops the classic MOS initJct seed and the
/// fetlim/limvds/pnjlim sequence (N_DEV_MOSFET1.C:2787, 2866). That changes
/// the Newton path and nothing else: each Berkeley level still solves a CMOS
/// inverter, at the operating point the limited solve reaches.
#[test]
fn classic_mos_levels_solve_with_voltage_limiting_disabled() {
    for level in [1, 2, 3] {
        let deck = format!(
            "classic MOS inverter with and without voltage limiting\n\
             mn out in 0 0 nch w=10u l=1u\n\
             mp out in vdd vdd pch w=20u l=1u\n\
             vdd vdd 0 5\n\
             vin in 0 1\n\
             .model nch nmos level={level} vto=0.7 kp=110u lambda=0.04 gamma=0.4 phi=0.7\n\
             .model pch pmos level={level} vto=-0.7 kp=50u lambda=0.05 gamma=0.4 phi=0.7\n\
             .op\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("inverter deck parses");
        let output = |device_voltage_limiting: bool| {
            Engine::new(SimulationConfig {
                device_voltage_limiting,
                ..SimulationConfig::default()
            })
            .run_dc_op(&netlist)
            .unwrap_or_else(|err| {
                panic!("LEVEL={level} with VOLTLIM={device_voltage_limiting} should run: {err}")
            })
            .try_voltage_named("out")
            .unwrap_or_else(|| panic!("missing V(out) for LEVEL={level}"))
        };
        let (limited, unlimited) = (output(true), output(false));
        assert!(
            (limited - unlimited).abs() <= 1.0e-6,
            "LEVEL={level}: V(out) {limited} limited, {unlimited} unlimited"
        );
    }
}

/// QSPICE and LTspice give a classic MOSFET no diffusion squares unless the
/// instance names them, so RSH alone adds no series resistance. ngspice
/// (mos2set.c:159) and Xyce (N_DEV_MOSFET2.C:96) default NRD and NRS to
/// one. Four level-2 NMOS in series under a PMOS load at 125 C, RSH 28 and
/// 92 ohm, no NRD or NRS: QSPICE V(out) = 4.006006 and LTspice 4.006222;
/// ngspice-46 3.943343 and Xyce 7.10 3.943384, as LTspice prints with
/// nrd=1 nrs=1 on every device (3.943376).
#[test]
fn a_classic_mosfet_without_diffusion_squares_has_no_sheet_resistance_in_the_default_dialect() {
    use rspice_core::engine::SpiceDialect;
    let deck = "nmos stack
.model nenh nmos level=2 vto=0.6 pb=0.7 cgso=1.5e-10 cgdo=1.5e-10 rsh=28 cj=1.75e-4
+ mj=0.65 cjsw=4e-10 mjsw=0.3 tox=3.5e-8 nsub=7e15 xj=2e-7 ld=2.5e-7 uo=700
+ ucrit=7e4 uexp=0.13 vmax=5e4 neff=3 delta=1.5
.model penh pmos level=2 vto=-0.6 pb=0.7 cgso=1.3e-10 cgdo=1.3e-10 rsh=92 cj=2.25e-4
+ mj=0.5 cjsw=3e-10 mjsw=0.3 tox=3.5e-8 nsub=5e15 xj=1e-7 ld=2.5e-7 uo=270
+ ucrit=9e4 uexp=0.35 vmax=3e4 neff=1.5 delta=1
vdd vdd 0 5
vg g 0 5
va a 0 0
mp out a vdd vdd penh w=20u l=2u
m0 out g n0 0 nenh w=10u l=2u ad=50p as=50p pd=30u ps=30u
m1 n0 g n1 0 nenh w=10u l=2u ad=50p as=50p pd=30u ps=30u
m2 n1 g n2 0 nenh w=10u l=2u ad=50p as=50p pd=30u ps=30u
m3 n2 g 0 0 nenh w=10u l=2u ad=50p as=50p pd=30u ps=30u
.temp 125
.op
.end
";
    let netlist = Netlist::parse(deck).expect("stack deck parses");
    for (dialect, expected) in [
        (SpiceDialect::BestAvailable, 4.006006),
        (SpiceDialect::Ngspice, 3.943343),
        (SpiceDialect::Xyce, 3.943384),
    ] {
        let out = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&netlist)
            .unwrap_or_else(|err| panic!("{dialect:?}: {err}"))
            .try_voltage_named("out")
            .expect("V(out)");
        assert!(
            (out - expected).abs() <= 1.0e-3,
            "{dialect:?}: V(out) = {out}, expected {expected}"
        );
    }
}

/// LTspice and ngspice-46 give a MOS6 MOSFET no diffusion squares unless the
/// instance names them, and a BSIM2 MOSFET one; Xyce 7.10 gives MOS6 one and
/// has no BSIM2, and QSPICE has neither model. A 50u/10u NMOS at VGS 1.8 V
/// and VDS 50 mV with RSH 35 ohm: MOS6 I(VDS) LTspice and ngspice
/// -2.590772e-5 (-2.500139e-5 with nrd=1 nrs=1), Xyce -2.500139e-5; BSIM2
/// LTspice and ngspice -1.549564e-5 (-1.583432e-5 with nrd=0 nrs=0).
#[test]
fn mos6_and_bsim2_default_their_diffusion_squares_as_ltspice_and_ngspice() {
    use rspice_core::engine::SpiceDialect::{BestAvailable, Ngspice, Xyce};
    let mos6 = "level=6 vto=0.7 kc=1e-4";
    let bsim2 = "level=5 tox=0.03 vdd=5";
    for (card, dialect, expected) in [
        (mos6, BestAvailable, -2.590772e-5),
        (mos6, Ngspice, -2.590772e-5),
        (mos6, Xyce, -2.500139e-5),
        // LEVEL=5 is ngspice's BSIM2; the Best dialect runs it on EKV 2.6.
        (bsim2, Ngspice, -1.549564e-5),
    ] {
        let deck = format!(
            "diffusion squares\nvds d 0 0.05\nvgs g 0 1.8\nm1 d g 0 0 nm l=10u w=50u\n\
             .model nm nmos {card} rsh=35\n.op\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let current = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&netlist)
            .unwrap_or_else(|err| panic!("{card} {dialect:?}: {err}"))
            .branch_current_named("vds")
            .expect("I(vds)");
        assert!(
            (current - expected).abs() <= 1.0e-6 * expected.abs(),
            "{card} {dialect:?}: I(vds) = {current:e}, expected {expected:e}"
        );
    }
}

/// QSPICE and LTspice shunt a level 1, 2 or 3 channel with `.options gmin`,
/// drain to source, beside the junction GMIN; ngspice and Xyce do not. Fed
/// 5 V through 1e12 ohm at gmin = 1e-9, an off NMOS prints QSPICE V(m) =
/// 2.4736e-3 with its gate, source and bulk grounded and 2.4489e-3 with its
/// source on the drain: 1.0005e-9 S across the channel (LTspice 1e-9 S).
/// LTspice carries no channel shunt at level 6, and QSPICE has no level 6.
#[test]
fn only_the_native_classic_channel_carries_gmin() {
    use rspice_core::config::SpiceDialect;
    const GMIN: f64 = 1.0e-9;
    const FEED: f64 = 1.0e12;
    for (level, card) in [
        (1, "level=1 vto=0.7 kp=1e-4"),
        (2, "level=2 vto=0.7 kp=1e-4 tox=2.4e-8"),
        (3, "level=3 vto=0.7 kp=1e-4 tox=2.4e-8"),
        (6, "level=6 vto=0.7"),
    ] {
        // Keep LEVEL=6 coverage under all three input profiles. The model
        // override only applies to the classic LEVEL=1..3 devices.
        for (dialect, classic_mos_model) in [
            (SpiceDialect::BestAvailable, ClassicMosModel::Native),
            (SpiceDialect::Ngspice, ClassicMosModel::Spice3),
            (SpiceDialect::Xyce, ClassicMosModel::Xyce),
        ] {
            // The conductance from m to ground, fed through FEED.
            let conductance = |element: &str| {
                let deck = format!(
                    "channel gmin\nV1 5 0 5\nR1 5 m {FEED:e}\n{element}\n\
                     .model n nmos {card}\n.options gmin={GMIN:e}\n.op\n.end\n"
                );
                let netlist = Netlist::parse(&deck).expect("channel GMIN deck parses");
                let v = Engine::new(SimulationConfig {
                    spice_dialect: dialect,
                    classic_mos_model,
                    ..Default::default()
                })
                .run_dc_op(&netlist)
                .unwrap_or_else(|err| {
                    panic!("LEVEL={level} {classic_mos_model:?} {element}: {err}")
                })
                .try_voltage_named("m")
                .expect("V(m)");
                (5.0 - v) / (FEED * v)
            };
            let open = conductance("C1 m 0 1p");
            let channel_and_junction = conductance("M1 m 0 0 0 n w=10u l=1u") - open;
            let two_junctions = conductance("M1 m 0 m 0 n w=10u l=1u") - open;
            let channel = channel_and_junction - two_junctions / 2.0;
            let expected = if level <= 3 && classic_mos_model == ClassicMosModel::Native {
                GMIN
            } else {
                0.0
            };
            assert!(
                (channel - expected).abs() <= 1.0e-2 * GMIN,
                "LEVEL={level} {classic_mos_model:?}: drain-source conductance {channel:e}, \
                 expected {expected:e}"
            );
        }
    }
}
