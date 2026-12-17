//! Regression oracles ensuring HB/PAC linearizes the authored device law with
//! the deck's junction GMIN beside it, as DC and AC load it, and inserts no
//! other solver-conditioning conductance into the physical model.

use num_complex::Complex64;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

const F0: f64 = 1.0e6;
const OFFSET: f64 = 1.0e4;

fn pac_transfer(deck: &str, input: &str, output: &str) -> Complex64 {
    pac_transfer_sidebands(deck, input, output, 0)
}

fn pac_transfer_sidebands(deck: &str, input: &str, output: &str, sidebands: i32) -> Complex64 {
    pac_transfer_in(SimulationConfig::default(), deck, input, output, sidebands)
}

fn pac_transfer_in(
    simulation: SimulationConfig,
    deck: &str,
    input: &str,
    output: &str,
    sidebands: i32,
) -> Complex64 {
    let netlist = Netlist::parse(deck).expect("physical-Jacobian deck parses");
    let config = PacConfig::new()
        .with_fundamental(F0)
        .with_sweep(OFFSET, OFFSET, 1)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-sidebands, sidebands)
        .with_tolerances(1.0e-10, 1.0e-15)
        .with_input_source(input)
        .with_output_node(output);
    Engine::new(simulation)
        .run_pac(&netlist, config)
        .expect("static PAC derivative solve completes")
        .result
        .conversion_matrix
        .get(0, 0, 0)
        .expect("one-point PAC conversion transfer is retained")
}

fn ac_voltage(deck: &str, output: &str) -> Complex64 {
    let netlist = Netlist::parse(deck).expect("static AC oracle deck parses");
    let point = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[OFFSET])
        .expect("static AC derivative oracle completes")
        .pop()
        .expect("one AC point is retained");
    let node = point
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(output))
        .expect("AC output node is retained");
    point.voltages[node]
}

#[test]
fn cutoff_devices_shunt_a_very_high_impedance_pac_load_by_gmin_alone() {
    const LOAD: f64 = 1.0e15;
    const GMIN: f64 = 1.0e-12;
    // Each case names the GMIN conductances its device lays from the load to
    // AC ground: one beside a diode, two from a level-1 drain, beside its
    // bulk junction and across its channel, and none from a JFET drain. The
    // default dialect loads a JFET gate's GMIN as QSPICE does, from the gate
    // to the acting source, and QSPICE's AC of both JFET decks gives the
    // load's own 1e15 V/A.
    let cases = [
        (
            "diode",
            1.0,
            "\
* reverse-biased zero-IS diode on a high-impedance node
IIN 0 out DC 0
VBIAS bias 0 DC 1
D1 out bias DMOD
RLOAD out 0 1e15
.model DMOD D IS=0 N=1
.end
",
        ),
        (
            "cutoff MOS",
            2.0,
            "\
* cutoff zero-leakage MOS on a high-impedance node
IIN 0 out DC 0
VG gate 0 DC -1
M1 out gate 0 0 NMOD W=1u L=1u
RLOAD out 0 1e15
.model NMOD NMOS LEVEL=1 VTO=0.7 KP=1m LAMBDA=0 IS=0 JS=0
.end
",
        ),
        (
            "cutoff JFET",
            0.0,
            "\
* cutoff zero-leakage JFET on a high-impedance node
IIN 0 out DC 0
VG gate 0 DC -3
J1 out gate 0 JMOD
RLOAD out 0 1e15
.model JMOD NJF VTO=-2 BETA=1m LAMBDA=0 IS=0
.end
",
        ),
        (
            "zero-KP active MOS",
            2.0,
            "\
* zero-KP active MOS on a high-impedance node
IIN 0 out DC 0
VG gate 0 DC 1.5
M1 out gate 0 0 NMOD W=7u L=2u
RLOAD out 0 1e15
.model NMOD NMOS LEVEL=1 VTO=0.7 KP=0 LAMBDA=0 IS=0 JS=0
.end
",
        ),
        (
            "zero-BETA active JFET",
            0.0,
            "\
* zero-BETA active JFET on a high-impedance node
IIN 0 out DC 0
VG gate 0 DC 0
J1 out gate 0 JMOD
RLOAD out 0 1e15
.model JMOD NJF VTO=-2 BETA=0 LAMBDA=0 IS=0
.end
",
        ),
    ];

    // With no GMIN at all, junction or nodal, nothing shunts the load.
    let mut without_gmin = SimulationConfig::default();
    without_gmin.convergence_config.gmin_target = 0.0;
    without_gmin.convergence_config.junction_gmin_target = 0.0;
    for (kind, shunts, deck) in cases {
        let transfer = pac_transfer(deck, "IIN", "out");
        let expected = Complex64::new(1.0 / (1.0 / LOAD + shunts * GMIN), 0.0);
        assert!(
            (transfer - expected).norm() <= 1.0e-9 * expected.norm(),
            "{kind} shunts the load beyond its GMIN: got {transfer}, want {expected}"
        );
        let transfer = pac_transfer_in(without_gmin.clone(), deck, "IIN", "out", 0);
        let expected = Complex64::new(LOAD, 0.0);
        assert!(
            (transfer - expected).norm() <= 1.0e-9 * LOAD,
            "{kind} introduced a nonphysical cutoff shunt: got {transfer}, want {expected}"
        );
    }
}

#[test]
fn level1_mos_nonunity_geometry_matches_the_ordinary_ac_derivative() {
    let deck = "\
* non-unity Level-1 geometry
VDD vdd 0 DC 5
VIN gate 0 DC 1.5
RD vdd out 200
M1 out gate 0 0 NMOD W=6u L=3u
.model NMOD NMOS LEVEL=1 VTO=0.7 KP=1m LD=.5u LAMBDA=0 IS=0 JS=0
.end
";
    let pac = pac_transfer(deck, "VIN", "out");
    let ac_deck = deck.replace("VIN gate 0 DC 1.5", "VIN gate 0 DC 1.5 AC 1");
    let ordinary = ac_voltage(&ac_deck, "out");
    assert!(
        (pac - ordinary).norm() <= 2.0e-8 * ordinary.norm(),
        "non-unity W/Leff PAC derivative was {pac}, ordinary AC produced {ordinary}"
    );

    // beta=KP*W/(L-2*LD)=3mA/V^2 and gm=beta*(VGS-VTO)=2.4mS.
    let expected = Complex64::new(-0.48, 0.0);
    assert!(
        (pac - expected).norm() <= 2.0e-6,
        "non-unity W/Leff PAC derivative was {pac}, expected {expected}"
    );
}

#[test]
fn level1_subpicometer_effective_length_and_small_phi_match_ordinary_ac() {
    let deck = "\
* exact sub-picometer Leff and small PHI
VDD vdd 0 DC 5
VIN gate 0 DC 1.5
VB bulk 0 DC -3e-15
RD vdd out 200
M1 out gate 0 bulk NMOD W=1p L=1.5p
.model NMOD NMOS LEVEL=1 VTO=0.7 KP=1m LD=.5p GAMMA=1e6 PHI=1e-15 LAMBDA=0 IS=0 JS=0
.end
";
    let pac = pac_transfer(deck, "VIN", "out");
    let ac_deck = deck.replace("VIN gate 0 DC 1.5", "VIN gate 0 DC 1.5 AC 1");
    let ordinary = ac_voltage(&ac_deck, "out");
    assert!(
        (pac - ordinary).norm() <= 2.0e-8 * ordinary.norm(),
        "sub-picometer Leff/small-PHI PAC derivative was {pac}, ordinary AC produced {ordinary}"
    );
    assert!(
        pac.re < -0.25 && pac.re > -0.35,
        "fixture must exercise the intended finite strong-inversion gain, got {pac}"
    );
}

#[test]
fn exact_hb_switch_preserves_small_ron_large_roff_and_small_smooth() {
    let off = pac_transfer(
        "\
* exact off-state voltage switch
IIN 0 out DC 0
VCTRL ctrl 0 DC -1
S1 out 0 ctrl 0 SMOD
RLOAD out 0 1e15
.model SMOD VSWITCH (VT=0 VH=0 RON=1e-12 ROFF=1e15 SMOOTH=1e-12)
.end
",
        "IIN",
        "out",
    );
    let expected_off = Complex64::new(5.0e14, 0.0);
    assert!(
        (off - expected_off).norm() <= 1.0e-9 * expected_off.norm(),
        "exact-HB off-state switch transfer was {off}, expected {expected_off}"
    );

    let on = pac_transfer(
        "\
* exact on-state voltage switch
IIN 0 out DC 0
VCTRL ctrl 0 DC 1
S1 out 0 ctrl 0 SMOD
RLOAD out 0 1e15
.model SMOD VSWITCH (VT=0 VH=0 RON=1e-12 ROFF=1e15 SMOOTH=1e-12)
.end
",
        "IIN",
        "out",
    );
    let expected_on = Complex64::new(1.0e-12, 0.0);
    assert!(
        (on - expected_on).norm() <= 1.0e-9 * expected_on.norm(),
        "exact-HB on-state switch transfer was {on}, expected {expected_on}"
    );
}

#[test]
fn exact_hb_rejects_stateful_and_xyce_curve_voltage_switches() {
    for (parameters, expected) in [
        ("VT=0 VH=.1 RON=1 ROFF=1e6 SMOOTH=.1", "hysteresis"),
        ("ON=1 OFF=0 RON=1 ROFF=1e6", "Xyce ON/OFF curve"),
    ] {
        let deck = format!(
            "* unsupported exact-HB switch semantics\nVCTRL ctrl 0 DC 0\nS1 out 0 ctrl 0 SMOD\nR1 out 0 1k\n.model SMOD VSWITCH ({parameters})\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("unsupported switch fixture parses");
        let error = Engine::new(SimulationConfig::default())
            .run_pac(
                &netlist,
                PacConfig::new()
                    .with_fundamental(F0)
                    .with_sweep(OFFSET, OFFSET, 1)
                    .with_input_source("VCTRL")
                    .with_output_node("out"),
            )
            .expect_err("unsupported switch semantics must fail before PAC solving");
        assert!(
            error.to_string().contains(expected),
            "wrong exact-HB switch rejection for {parameters}: {error}"
        );
    }
}

#[test]
fn zero_pump_pac_uses_exact_static_diode_and_zero_lambda_mos_derivatives() {
    let diode_deck = "\
* diode small-signal resistance at an exact DC current
IBIAS 0 out DC 1m
IIN 0 out DC 0
D1 out 0 DMOD
.model DMOD D IS=1p N=1
.end
";
    let diode = pac_transfer(diode_deck, "IIN", "out");
    let diode_ac_deck = diode_deck.replace("IIN 0 out DC 0", "IIN 0 out DC 0 AC 1");
    let expected_diode = ac_voltage(&diode_ac_deck, "out");
    assert!(
        (diode - expected_diode).norm() <= 2.0e-8 * expected_diode.norm(),
        "PAC diode derivative was {diode}, ordinary AC produced {expected_diode}"
    );

    let mos_deck = "\
* common-source Level-1 MOS with exactly zero channel-length modulation
VDD vdd 0 DC 5
VIN gate 0 DC 1.5
RD vdd out 1k
M1 out gate 0 0 NMOD W=1u L=1u
.model NMOD NMOS LEVEL=1 VTO=0.7 KP=1m LAMBDA=0 IS=0 JS=0
.end
";
    let mos = pac_transfer(mos_deck, "VIN", "out");
    let mos_ac_deck = mos_deck.replace("VIN gate 0 DC 1.5", "VIN gate 0 DC 1.5 AC 1");
    let ordinary_mos = ac_voltage(&mos_ac_deck, "out");
    assert!(
        (mos - ordinary_mos).norm() <= 2.0e-8 * ordinary_mos.norm(),
        "PAC zero-pump MOS derivative was {mos}, ordinary AC produced {ordinary_mos}"
    );
    // HB's Level-1 law is Id=0.5*KP*(VGS-VTO)^2 in saturation, so
    // gm=KP*(VGS-VTO)=0.8 mS. With lambda=0 the authored gds is exactly
    // zero and the 1 kohm drain resistor gives Av=-gm*R=-0.8.
    let expected_mos = Complex64::new(-0.8, 0.0);
    assert!(
        (mos - expected_mos).norm() <= 2.0e-6,
        "PAC zero-LAMBDA MOS derivative was {mos}, expected {expected_mos}"
    );
}

#[test]
fn forward_body_mos1_gain_matches_the_threshold_derivative_in_ac_and_pac() {
    for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
        for inverse in [false, true] {
            for body in [-0.5_f64, 0.2, 1.1, 1.3] {
                let terminals = if inverse {
                    "0 gate out bulk"
                } else {
                    "out gate 0 bulk"
                };
                let deck = format!(
                    "MOS1 continued body derivative\nVDD supply 0 {}\nVG gate 0 {}\nVB bulk 0 DC {}\nRL supply out 1k\nM1 {terminals} mm W=2u L=1u M=5\n.model mm {kind}(LEVEL=1 VTO={p} KP=100u GAMMA=0.4 PHI=0.6 IS=0)\n.options GMIN=0\n.end\n",
                    p * 3.0,
                    p * 1.4,
                    p * body
                );
                let pac = pac_transfer(&deck, "VB", "out");
                let ac = ac_voltage(
                    &deck.replace(
                        &format!("VB bulk 0 DC {}", p * body),
                        &format!("VB bulk 0 DC {} AC 1", p * body),
                    ),
                    "out",
                );
                let root = 0.6_f64.sqrt();
                let barrier = if body <= 0.0 {
                    (0.6 - body).sqrt()
                } else {
                    (root - body / (2.0 * root)).max(0.0)
                };
                let threshold = 1.0 + 0.4 * (barrier - root);
                let slope = if barrier == 0.0 {
                    0.0
                } else if body > 0.0 {
                    0.4 / (2.0 * root)
                } else {
                    0.4 / (2.0 * barrier)
                };
                let expected = Complex64::new(-(1.4 - threshold) * slope, 0.0);
                for actual in [ac, pac] {
                    assert!(
                        (actual - expected).norm() < 2e-8,
                        "{kind} inverse={inverse} Vbs={body}: {actual} vs {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn native_gp_pac_includes_private_base_charge_and_branch_equations() {
    for base in ["RB=1k RBM=20", "RB=1k"] {
        let output = if base.contains("RBM") {
            "Q1.__bi.internal"
        } else {
            "Q1.__bint"
        };
        let deck = format!(
            "GP PAC RC oracle\nV1 in 0 DC -1\nQ1 0 in 0 qm AREA=2 M=3\n.model qm NPN(LEVEL=1 IS=0 {base} CJE=100p CJC=200p MJE=0 MJC=0 XCJC=.25)\n.end\n"
        );
        // Each of the M=3 devices puts RB/AREA = 500 Ohm in front of its two
        // junctions, each with GMIN = 1e-12 S beside it: 1e-9 of damping.
        let damping = 500.0 * 2.0 * 1e-12;
        let expected = Complex64::new(1.0, 0.0)
            / Complex64::new(1.0 + damping, std::f64::consts::TAU * OFFSET * 150e-9);
        // The 65-sideband private-base circuit crosses the automatic Krylov
        // threshold, exercising the full-MNA periodic preconditioner too.
        for sidebands in [0, 32] {
            let actual = pac_transfer_sidebands(&deck, "V1", output, sidebands);
            assert!(
                (actual - expected).norm() < 1e-10,
                "{base} sidebands={sidebands}: {actual} vs {expected}"
            );
        }
    }
}

/// The limit is active throughout the sine. The 1 ohm feed loses exactly
/// 50 mV, so all of the fundamental gets through. QPSS uses two-sided bins.
#[test]
fn limited_switch_keeps_its_current_ceiling_in_hb_and_qpss() {
    use rspice_core::analysis::harmonic_balance::HbConfig;
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicGrid;
    use rspice_core::engine::QpssConfig;

    let engine = Engine::default();
    for sign in [1.0_f64, -1.0] {
        let deck = format!(
            "held switch\nV1 in 0 SIN({sign} .1 1meg)\nVc c 0 3\nR1 in out 1\n\
             S1 out 0 c 0 swm\n.model swm SW(Ron=1 Roff=1k Vt=1 Ilimit=50m)\n.end\n"
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let hb = engine
            .run_hb(&netlist, HbConfig::new(F0).with_harmonics(3))
            .unwrap();
        let out = &hb
            .result
            .spectral_voltages
            .iter()
            .find(|node| node.node_name.eq_ignore_ascii_case("out"))
            .unwrap()
            .coefficients;
        assert!((out[0] - 0.95 * sign).norm() < 1e-8);
        assert!((out[1] - Complex64::new(0.0, -0.1)).norm() < 1e-8);

        let point = engine
            .run_qpss(
                &netlist,
                QpssConfig::new(vec![F0, F0 * std::f64::consts::SQRT_2], vec![1, 1]),
            )
            .unwrap();
        let grid = QuasiPeriodicGrid::new_with_abort(
            point.resolved_grid_config().unwrap(),
            &rspice_core::ResourceLimits::default(),
            &rspice_core::NoAbort,
        )
        .unwrap();
        let row = point
            .node_names()
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .unwrap();
        let bin = |tuple: [i32; 2]| point.spectra()[row][grid.index_of(&tuple).unwrap()];
        assert!((bin([0, 0]) - 0.95 * sign).norm() < 1e-8);
        assert!((bin([1, 0]) * 2.0 - Complex64::new(0.0, -0.1)).norm() < 1e-8);
    }
}

#[test]
fn switch_pac_uses_the_dc_terminal_law_on_both_sides_of_the_knee() {
    for (voltage, params, gain) in [
        (1.0, "ILIMIT=50m", 1.0),
        (-1.0, "ILIMIT=50m", 1.0),
        (0.099, "ILIMIT=50m", 0.5),
        (-0.099, "ILIMIT=50m", 0.5),
        (0.101, "ILIMIT=50m", 1.0),
        (-0.101, "ILIMIT=50m", 1.0),
        (0.09, "VSER=.02 ILIMIT=.05", 1.0),
        (0.09, "VSER=-.02 ILIMIT=.05", 0.5),
        (1.0, "", 0.5),
    ] {
        let deck = format!(
            "held switch\nV1 in 0 DC {voltage} AC 1\nVc c 0 3\nR1 in out 1\n\
             S1 out 0 c 0 swm\n.model swm SW(Ron=1 Roff=1k Vt=1 {params})\n.end\n"
        );
        let ac = ac_voltage(&deck, "out");
        let pac = pac_transfer(&deck, "V1", "out");
        assert!((ac - gain).norm() < 1e-8, "{deck} AC {ac}");
        assert!((pac - ac).norm() < 1e-8, "{deck} PAC {pac}, AC {ac}");
    }
}

#[test]
fn switch_pac_retains_control_slopes_for_series_voltage_and_bent_limits() {
    for params in ["SMOOTH=.3 VSER=-.1", "LEVEL=2 VH=-.5 ILIMIT=50m"] {
        let deck = format!(
            "control slope\nV1 in 0 1\nVc c 0 DC 1 AC 1\nR1 in out 10\n\
             S1 out 0 c 0 swm\n.model swm SW(Ron=1 Roff=1k Vt=1 {params})\n.end\n"
        );
        let ac = ac_voltage(&deck, "out");
        let pac = pac_transfer(&deck, "Vc", "out");
        assert!(ac.norm() > 1e-3);
        assert!((pac - ac).norm() < 1e-6, "{params} PAC {pac}, AC {ac}");
    }
}

#[test]
fn gshunt_loads_the_hb_bias_while_rshunt_also_loads_pac() {
    use rspice_core::analysis::harmonic_balance::HbConfig;

    for (options, bias, gain) in [
        ("", 0.5, 0.5),
        (".options GSHUNT=1m", 1.0 / 3.0, 0.5),
        (".options RSHUNT=1k", 1.0 / 3.0, 1.0 / 3.0),
        (".options GSHUNT=1m RSHUNT=1k", 0.25, 1.0 / 3.0),
    ] {
        let deck =
            format!("Divider\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nR2 out 0 1k\n{options}\n.end\n");
        let net = Netlist::parse(&deck).unwrap();
        let hb = Engine::default()
            .run_hb(&net, HbConfig::new(F0).with_harmonics(2))
            .unwrap();
        let voltage = hb
            .result
            .spectral_voltages
            .iter()
            .find(|node| node.node_name.eq_ignore_ascii_case("out"))
            .unwrap()
            .coefficients[0];
        assert!(
            (voltage - bias).norm() < 1e-9,
            "{options} HB bias {voltage}"
        );
        for actual in [ac_voltage(&deck, "out"), pac_transfer(&deck, "V1", "out")] {
            assert!(
                (actual - gain).norm() < 1e-9,
                "{options} small-signal gain {actual}"
            );
        }
    }
}
