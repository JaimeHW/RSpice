//! QSPICE runs a forward-biased junction law until its conductance reaches a
//! fixed limit, and on its tangent from there: 1e6 S times AREA*M for a
//! diode and 1000·M S for each of a MOSFET's bulk junctions. The default
//! model follows it. The explicit SPICE3 and Xyce MOS laws keep the exponential.
//! Every reference value below is QSPICE's (`QSPICE64 -ascii`) on the deck
//! written here, unless a test names another simulator.

use rspice_core::config::ClassicMosModel;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;

/// The current a bare diode draws at `bias` volts, from an operating point.
fn diode_current(dialect: SpiceDialect, bias: f64, instance: &str, model: &str, gmin: f64) -> f64 {
    let deck = format!(
        "* junction limit\nv1 a 0 {bias}\nd1 a 0 dm {instance}\n.model dm d {model}\n\
         .options gmin={gmin:e}\n.op\n.end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| panic!("op failed: {error}\n{deck}"));
    -result
        .branch_current_named("v1")
        .unwrap_or_else(|| panic!("missing v1 branch in {:?}", result.branch_names))
}

fn assert_rel_close(label: &str, got: f64, expected: f64, rel_tol: f64) {
    let rel = (got - expected).abs() / expected.abs().max(1e-30);
    assert!(
        rel <= rel_tol,
        "{label}: got {got:.12e}, expected {expected:.12e} (rel {rel:.3e} > {rel_tol:.1e})"
    );
}

/// A forward-biased diode's law (the IS exponential with its IKF knee plus
/// the ISR recombination term) runs until its conductance reaches 1e6 S
/// times AREA*M and on its tangent from there, whatever GMIN, IS or N: the
/// tangent of IS=1e-14 leaves the exponential at 1.0707 V and draws
/// 4.929e6 A at 6 V. QSPICE's own knee sits a few microvolts off the law's,
/// a few parts in 1e9 of the current at 6 V, and 5.7e-7 with IKF, whose
/// knee QSPICE finds on the IS conductance scaled by the IKF factor without
/// its derivative. LTspice 17.2.4 limits at AREA*M/GMIN instead, 4.57e12 A
/// at 6 V, which the default dialect followed.
#[test]
fn a_diode_stops_steepening_at_1e6_area_m_siemens_as_qspice_does() {
    // (instance, model, GMIN, QSPICE current at 6 V, tolerance, the slope)
    let cases = [
        ("", "is=1e-14", 1e-12, 4_929_273.909_939_796, 1e-8, 1e6),
        ("", "is=1e-14 n=2", 1e-12, 3_822_691.486_271_104, 1e-8, 1e6),
        ("", "is=1e-14", 1e-9, 4_929_273.909_939_801, 1e-8, 1e6),
        ("10", "is=1e-14", 1e-12, 49_292_739.099_397_96, 1e-8, 1e7),
        ("m=10", "is=1e-14", 1e-12, 49_292_739.099_397_96, 1e-8, 1e7),
        (
            "",
            "is=1e-14 isr=1e-10 nr=2",
            1e-12,
            4_929_273.963_963_118,
            1e-8,
            1e6,
        ),
        (
            "",
            "is=1e-100 isr=1e-10 nr=2",
            1e-12,
            4_292_112.411_704_708,
            1e-8,
            1e6,
        ),
        (
            "10",
            "is=1e-100 isr=1e-10 nr=2",
            1e-12,
            42_921_124.117_047_08,
            1e-8,
            1e7,
        ),
        (
            "",
            "is=1e-14 ikf=1e-3",
            1e-12,
            4_487_798.553_258_083,
            1e-6,
            1e6,
        ),
    ];
    for (instance, model, gmin, at_6, tol, slope) in cases {
        let label = format!("d1 {instance} ({model}) gmin={gmin:e}");
        let current = diode_current(SpiceDialect::BestAvailable, 6.0, instance, model, gmin);
        assert_rel_close(&format!("{label} at 6 V"), current, at_6, tol);
        let below = diode_current(SpiceDialect::BestAvailable, 5.995, instance, model, gmin);
        assert_rel_close(
            &format!("{label} slope"),
            (current - below) / 0.005,
            slope,
            1e-6,
        );
    }
    // ngspice and Xyce run the exponential on: 3.8e19 A at 2 V, where the
    // tangent gives 9.3e5 A.
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let current = diode_current(dialect, 2.0, "", "is=1e-14", 1e-12);
        assert!(current > 1e19, "{dialect:?}: {current:e}");
    }
}

/// QSPICE limits only forward bias: BV=5, IBV=1e-10 runs its breakdown
/// exponential on to an argument of 500 (-17.93 V) and on its tangent from
/// there, where LTspice 17.2.4 bends it onto a 1e12 S tangent at -6.2157 V.
#[test]
fn diode_breakdown_runs_its_exponential_on_as_qspice_does() {
    let model = "is=1e-14 bv=5 ibv=1e-10";
    for (bias, expected) in [
        (-5.165, -5.895_638_933_626_009e-8),
        (-5.5, -2.485_607_740_470_996e-2),
        (-6.0, -6_178_245.836_750_507),
        (-12.0, -3.436_024_852_166_666e107),
        (-20.0, -1.136_010_528_736_389e209),
        (-40.0, -1.198_925_812_316_579e210),
    ] {
        let current = diode_current(SpiceDialect::BestAvailable, bias, "", model, 1e-12);
        assert_rel_close(&format!("BV=5 at {bias} V"), current, expected, 1e-9);
    }
}

/// The current a bare NMOS draws into its bulk at `bias` volts, with drain,
/// gate and source grounded, so both bulk junctions are forward biased.
fn bulk_current(
    classic_mos_model: ClassicMosModel,
    bias: f64,
    instance: &str,
    model: &str,
    gmin: f64,
) -> f64 {
    let deck = format!(
        "* bulk junction limit\nv1 b 0 {bias}\nm1 0 0 0 b nm {instance}\n.model nm nmos {model}\n\
         .options gmin={gmin:e}\n.op\n.end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    // Keep ngspice syntax for LEVEL=9 (MOS9). LEVEL=1..3 select the
    // junction equations independently, including the native QSPICE law.
    let result = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Ngspice,
        classic_mos_model,
        ..Default::default()
    })
    .run_dc_op(&netlist)
    .unwrap_or_else(|error| panic!("op failed: {error}\n{deck}"));
    -result
        .branch_current_named("v1")
        .unwrap_or_else(|| panic!("missing v1 branch in {:?}", result.branch_names))
}

/// Each bulk junction of a level 1, 2 or 3 MOSFET runs on its tangent past
/// 1000·M S in QSPICE: with the bulk at 6 V both junctions conduct, and the
/// bulk current rises at exactly 2000 S at GMIN 1e-12 and 1e-9 alike, and
/// 20000 S at M=10. AD/AS with JS move only the knee (JS*AD = 1e-14 A here
/// gives the IS=1e-14 current), and levels 2 and 3 match level 1. LTspice
/// 17.2.4 limits at M/GMIN instead (2e12 S, 9.14e12 A at 6 V), which the
/// default dialect followed.
#[test]
fn a_mos_bulk_junction_stops_steepening_at_1000_m_siemens_as_qspice_does() {
    // (instance, model, GMIN, QSPICE bulk current at 6 V, its slope there)
    let cases = [
        ("", "level=1 is=1e-14", 1e-12, 10_215.885_055_412_05, 2e3),
        ("", "level=1 is=1e-14", 1e-9, 10_215.885_055_424_03, 2e3),
        (
            "m=10",
            "level=1 is=1e-14",
            1e-12,
            102_158.850_554_120_4,
            2e4,
        ),
        (
            "ad=1e-10 as=1e-10",
            "level=1 js=1e-4",
            1e-12,
            10_215.885_055_412_05,
            2e3,
        ),
        ("", "level=2 is=1e-14", 1e-12, 10_215.885_055_412_05, 2e3),
        ("", "level=3 is=1e-14", 1e-12, 10_215.885_055_412_05, 2e3),
    ];
    for (instance, model, gmin, at_6, slope) in cases {
        let label = format!("m1 {instance} ({model}) gmin={gmin:e}");
        let current = bulk_current(ClassicMosModel::Native, 6.0, instance, model, gmin);
        assert_rel_close(&format!("{label} at 6 V"), current, at_6, 1e-9);
        let below = bulk_current(ClassicMosModel::Native, 5.995, instance, model, gmin);
        assert_rel_close(
            &format!("{label} slope"),
            (current - below) / 0.005,
            slope,
            1e-6,
        );
    }
    // ngspice and Xyce run the exponential on: 7.6e19 A at 2 V.
    for law in [ClassicMosModel::Spice3, ClassicMosModel::Xyce] {
        let current = bulk_current(law, 2.0, "", "level=1 is=1e-14", 1e-12);
        assert!(current > 1e19, "{law:?}: {current:e}");
    }
}

/// A reverse-biased bulk junction of a level 1, 2 or 3 MOSFET runs its
/// exponential on in QSPICE (and LTspice 26.1.1): two junctions with
/// IS=1e-9 draw `2*(IS*(exp(V/Vt) - 1) + GMIN*V)` at every bias, where
/// ngspice-46's MOS1 and MOS2 hold each at `GMIN*V - IS` past -3 Vt and read
/// up to 4.8e-2 more at -0.08 V. The default dialect held them too.
#[test]
fn a_reverse_mos_bulk_junction_runs_its_exponential_on_as_qspice_does() {
    // (bias, QSPICE bulk current, ngspice-46's level-1 and level-2 one)
    let cases = [
        (-0.08, -1.909_268_098_006e-9, -2.000_000_16e-9),
        (-0.1, -1.958_126_293_677e-9, -2.000_000_2e-9),
        (-0.15, -1.993_941_310_249e-9, -2.000_000_3e-9),
    ];
    for level in 1..=3 {
        let model = format!("level={level} vto=5 kp=1e-4 is=1e-9");
        for (bias, qspice, ngspice) in cases {
            let label = format!("level {level} at {bias} V");
            let current = bulk_current(ClassicMosModel::Native, bias, "", &model, 1e-15);
            assert_rel_close(&format!("{label}, native model"), current, qspice, 1e-9);
            if level < 3 {
                let current = bulk_current(ClassicMosModel::Spice3, bias, "", &model, 1e-15);
                assert_rel_close(&format!("{label}, SPICE3 model"), current, ngspice, 1e-9);
            }
        }
    }
}

/// ngspice's MOS3 and MOS9 leave a reverse bulk junction's exponential at
/// -3 Vt on a cubic tail that meets it there, where MOS1 and MOS2 hold it at
/// -IS. The values are ngspice-46's for two junctions with IS=1e-9.
#[test]
fn a_reverse_level_3_or_9_bulk_junction_runs_on_ngspice_s_cubic_tail() {
    // (bias, ngspice-46's level-3 and level-9 bulk current)
    let cases = [
        (-0.08, -1.909_139_974_149e-9),
        (-0.1, -1.953_479_784_844e-9),
        (-0.15, -1.986_216_473_287e-9),
        (-1.0, -1.999_955_479_585e-9),
    ];
    // Check the independent cubic equation against the published samples
    // at ngspice's thermal voltage and the simulator at the SI value.
    let tail = |v: f64, vt: f64| {
        let arg = (3.0 * vt / (v * std::f64::consts::E)).powi(3);
        2.0 * (-1e-9 * (1.0 + arg) + 1e-15 * v)
    };
    let ngspice_vt = 300.15 * 1.38064852e-23 / 1.6021766208e-19;
    let vt = 300.15 * 1.380649e-23 / 1.602176634e-19;
    for level in [3, 9] {
        let model = format!("level={level} vto=5 kp=1e-4 is=1e-9");
        for (bias, ngspice) in cases {
            assert_rel_close(
                "ngspice-46 cubic tail",
                tail(bias, ngspice_vt),
                ngspice,
                1e-9,
            );
            let current = bulk_current(ClassicMosModel::Spice3, bias, "", &model, 1e-15);
            assert_rel_close(
                &format!("level {level} at {bias} V"),
                current,
                tail(bias, vt),
                1e-9,
            );
        }
    }
}
