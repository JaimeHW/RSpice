//! LTspice runs a junction law until its conductance reaches a limit set by
//! GMIN, and on its tangent from there. The default dialect follows it for
//! diodes, and QSPICE's fixed 1000·M S limit for a MOSFET's bulk junctions;
//! the ngspice and Xyce dialects keep the exponential. Every reference value
//! below is LTspice 17.2.4 (`LTspice -b`) on the deck written here, unless a
//! test names QSPICE.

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

/// The whole diode law (the IS exponential with its IKF knee plus the ISR
/// recombination term) runs until its conductance reaches AREA*M/GMIN and
/// on its tangent from there: a slope of exactly 1e12 S at the default
/// GMIN, 1e9 S at GMIN=1e-9 and 1e13 S at AREA=10 or M=10. The tangent of
/// IS=1e-14 crosses zero current at 1.428064730 V (its knee is 1.4538 V).
/// The plain junctions agree to the 1.4e-6 the two tools' thermal voltages
/// differ by. With ISR or IKF, LTspice's tangent is 5e-7 to 2.4e-6 under
/// its limit (an iterated knee); the default dialect runs the limit itself.
#[test]
fn a_diode_stops_steepening_at_area_m_over_gmin_as_ltspice_does() {
    // (instance, model, GMIN, LTspice current at 6 V, its slope there)
    let cases = [
        ("", "is=1e-14", 1e-12, 4.571935270e12, 1e12, 1e-6),
        ("", "is=1e-14 n=2", 1e-12, 3.108014101e12, 1e12, 2e-6),
        ("", "is=1e-14", 1e-9, 4.750604035e9, 1e9, 1e-6),
        ("10", "is=1e-14", 1e-12, 4.571935270e13, 1e13, 1e-6),
        ("m=10", "is=1e-14", 1e-12, 4.571935270e13, 1e13, 1e-6),
        (
            "",
            "is=1e-14 isr=1e-10 nr=2",
            1e-12,
            4.571927681e12,
            9.999983e11,
            3e-6,
        ),
        (
            "",
            "is=1e-100 isr=1e-10 nr=2",
            1e-12,
            3.594221990e12,
            9.999976e11,
            4e-6,
        ),
        (
            "10",
            "is=1e-100 isr=1e-10 nr=2 m=0",
            1e-12,
            3.584462497e13,
            9.999995e12,
            3e-6,
        ),
        (
            "",
            "is=1e-14 ikf=1e-3",
            1e-12,
            3.763125442e12,
            9.999980e11,
            4e-6,
        ),
    ];
    for (instance, model, gmin, at_6, slope, tol) in cases {
        let label = format!("d1 {instance} ({model}) gmin={gmin:e}");
        let current = diode_current(SpiceDialect::BestAvailable, 6.0, instance, model, gmin);
        assert_rel_close(&format!("{label} at 6 V"), current, at_6, tol);
        let below = diode_current(SpiceDialect::BestAvailable, 5.995, instance, model, gmin);
        assert_rel_close(
            &format!("{label} slope"),
            (current - below) / 0.005,
            slope,
            3e-6,
        );
    }
    let at_6 = diode_current(SpiceDialect::BestAvailable, 6.0, "", "is=1e-14", 1e-12);
    let zero_crossing = 6.0 - at_6 / 1e12;
    assert!(
        (zero_crossing - 1.428064730).abs() < 1e-5,
        "the tangent crosses zero at {zero_crossing:.9} V, LTspice 1.428064730 V"
    );
    // ngspice and Xyce run the exponential on: 3.8e19 A at 2 V, where the
    // tangent gives 5.7e11 A.
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let current = diode_current(dialect, 2.0, "", "is=1e-14", 1e-12);
        assert!(current > 1e19, "{dialect:?}: {current:e}");
    }
}

/// Reverse breakdown runs on the same limit: BV=5, IBV=1e-10 has its knee
/// at -6.2157 V and a slope of exactly 1e12 S past it. Below the knee the
/// default dialect's breakdown sits 0.48 mV deeper than LTspice's (1.8 %
/// of the current at -5.165 V), which carries to the 8.2e-5 at -12 V.
#[test]
fn diode_breakdown_stops_steepening_at_area_m_over_gmin_as_ltspice_does() {
    let model = "is=1e-14 bv=5 ibv=1e-10";
    let current = diode_current(SpiceDialect::BestAvailable, -12.0, "", model, 1e-12);
    assert_rel_close("BV=5 at -12 V", current, -5.810160290e12, 1e-4);
    let above = diode_current(SpiceDialect::BestAvailable, -11.995, "", model, 1e-12);
    assert_rel_close("BV=5 slope", (above - current) / 0.005, 1e12, 1e-6);
}

/// The current a bare NMOS draws into its bulk at `bias` volts, with drain,
/// gate and source grounded, so both bulk junctions are forward biased.
fn bulk_current(dialect: SpiceDialect, bias: f64, instance: &str, model: &str, gmin: f64) -> f64 {
    let deck = format!(
        "* bulk junction limit\nv1 b 0 {bias}\nm1 0 0 0 b nm {instance}\n.model nm nmos {model}\n\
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
        let current = bulk_current(SpiceDialect::BestAvailable, 6.0, instance, model, gmin);
        assert_rel_close(&format!("{label} at 6 V"), current, at_6, 1e-9);
        let below = bulk_current(SpiceDialect::BestAvailable, 5.995, instance, model, gmin);
        assert_rel_close(
            &format!("{label} slope"),
            (current - below) / 0.005,
            slope,
            1e-6,
        );
    }
    // ngspice and Xyce run the exponential on: 7.6e19 A at 2 V.
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let current = bulk_current(dialect, 2.0, "", "level=1 is=1e-14", 1e-12);
        assert!(current > 1e19, "{dialect:?}: {current:e}");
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
            let current = bulk_current(SpiceDialect::BestAvailable, bias, "", &model, 1e-15);
            assert_rel_close(&format!("{label}, default dialect"), current, qspice, 1e-9);
            if level < 3 {
                let current = bulk_current(SpiceDialect::Ngspice, bias, "", &model, 1e-15);
                assert_rel_close(&format!("{label}, ngspice dialect"), current, ngspice, 1e-9);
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
    for level in [3, 9] {
        let model = format!("level={level} vto=5 kp=1e-4 is=1e-9");
        for (bias, ngspice) in cases {
            let current = bulk_current(SpiceDialect::Ngspice, bias, "", &model, 1e-15);
            assert_rel_close(
                &format!("level {level} at {bias} V"),
                current,
                ngspice,
                1e-9,
            );
        }
    }
}
