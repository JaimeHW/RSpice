//! The default dialect's diode follows LTspice's junction law, and QSPICE's
//! where the two differ; the ngspice dialect keeps ngspice's. Every LTspice
//! value below is LTspice 17.2.4 (`LTspice -b`, `.dc` sweep), every QSPICE
//! value QSPICE 80 (`.op`) and every ngspice value ngspice-46 (`.op`), on a
//! bare diode at the bias given. LTspice's and RSpice's thermal voltages
//! differ by 1.4e-6, which bounds the agreement.

use rspice_core::config::DiodeConstants;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;

/// The current a bare diode draws at `bias` volts, from an operating point.
fn diode_current(dialect: SpiceDialect, bias: f64, instance: &str, model: &str) -> f64 {
    diode_current_at(dialect, 27.0, bias, instance, model)
}

/// [`diode_current`] at `temperature` degrees Celsius.
fn diode_current_at(
    dialect: SpiceDialect,
    temperature: f64,
    bias: f64,
    instance: &str,
    model: &str,
) -> f64 {
    let deck = format!(
        "* diode law\nv1 a 0 {bias}\nd1 a 0 dm {instance}\n.model dm d {model}\n\
         .temp {temperature}\n.op\n.end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    // Match the k/q of the recorded instrument. The geometric LEVEL=3
    // reference is also ngspice-46, even when exercising the native parser.
    let diode_constants = if dialect == SpiceDialect::Ngspice || model.starts_with("level=3 ") {
        DiodeConstants::Codata2014
    } else {
        DiodeConstants::Si
    };
    let result = Engine::new(SimulationConfig {
        diode_constants,
        ..SimulationConfig::default().with_spice_dialect(dialect)
    })
    .run_dc_op(&netlist)
    .unwrap_or_else(|error| panic!("op failed: {error}\n{deck}"));
    -result
        .branch_current_named("v1")
        .unwrap_or_else(|| panic!("missing v1 branch in {:?}", result.branch_names))
}

fn assert_rel_close(label: &str, got: f64, expected: f64, rel_tol: f64) {
    let rel = (got - expected).abs() / expected.abs().max(1e-300);
    assert!(
        rel <= rel_tol,
        "{label}: got {got:.12e}, expected {expected:.12e} (rel {rel:.3e} > {rel_tol:.1e})"
    );
}

#[test]
fn instance_n_stacks_junctions_independently_of_model_n() {
    for count in ["0", "-1", "1e400"] {
        let net = Netlist::parse(&format!(
            "invalid stack\nD1 p 0 dm N={count}\n.model dm D\n.end"
        ))
        .unwrap();
        let error = Engine::default().build_circuit(&net).err().unwrap();
        assert!(error.to_string().contains("series count"), "{error}");
    }
    let model = "is=1e-14 n=1.3 bv=4 nbv=1.2 ibv=1m tbv1=.001";
    for bias in [0.55, -4.25] {
        let current = |v, p| diode_current_at(SpiceDialect::BestAvailable, 65.0, v, p, model);
        assert_rel_close(
            "fractional series count",
            current(1.5 * bias, "M=3 N=1.5"),
            current(bias, "M=3"),
            1e-9,
        );
    }

    let [stack, pair] = ["D1 p 0 dm N=2", "D1 p m dm\nD2 m 0 dm"].map(|devices| {
        let devices = devices.replace("dm", "dm M=3 AREA=1.3 TEMP=80");
        let deck = format!(
            "* diode stack\nI1 0 p DC 1m AC 1 PWL(0 1m 5n 1m 12n 2m 20n 1.6m)\n{devices}\n\
             .model dm D(IS=1e-14 N=1.3 RS=10 CJO=5p TT=5n VJ=.8 KF=1e-10 AF=1.3)\n.end"
        );
        let net = Netlist::parse(&deck).unwrap();
        let engine = Engine::default();
        let ac = engine.run_ac(&net, &[1e7]).unwrap()[0].voltages[0];
        let noise = engine.run_noise(&net, 1, &[1.0, 1e9], 300.15).unwrap();
        let tran = engine.run_tran(&net, 20e-9, 1e-10).unwrap();
        let v = tran.try_voltage_waveform_named("p").unwrap();
        [
            ac.re,
            ac.im,
            noise[0].output_noise_density,
            noise[1].output_noise_density,
            v[0],
            v[v.len() - 1],
        ]
    });
    for (got, expected) in stack.into_iter().zip(pair) {
        assert_rel_close("two equal series diodes", got, expected, 1e-6);
    }
}

/// LTspice sums `IS*(exp(V/(N*Vt))-1)` and `-IBV*exp(-(V+BV)/(NBV*Vt))`
/// at every bias. It does not match BV to IBV, has no cubic reverse
/// continuation, defaults NBV to 1 and IBV to 1e-10, and scales IBV with
/// AREA and M.
#[test]
fn the_default_diode_sums_ltspice_breakdown_at_every_bias() {
    let rb = "is=1e-14 bv=5 ibv=1e-10";
    // (instance, model, bias, LTspice current, tolerance)
    let cases = [
        ("", rb, 0.6, 1.1871580608e-04, 1e-4),
        ("", rb, -4.8, -4.8538359563e-12, 1e-4),
        ("", rb, -5.165, -5.8955994866e-08, 1e-4),
        ("", rb, -5.5, -2.4855573397e-02, 1e-4),
        (
            "",
            "is=1e-14 bv=5 ibv=1e-10 nbv=2",
            -5.33,
            -5.8956159866e-08,
            1e-4,
        ),
        ("10", rb, -5.275, -4.1446049255e-05, 1e-4),
        ("m=10", rb, -4.765, -4.9782793688e-12, 1e-4),
        (
            "",
            "is=1e-14 bv=5 ibv=1e-3",
            -4.345,
            -4.3650460385e-12,
            1e-4,
        ),
        (
            "",
            "is=1e-14 n=2 bv=5 ibv=1e-10",
            -4.91,
            -8.0019367282e-12,
            1e-4,
        ),
        ("", "is=1e-14 bv=5", -5.795, -2.2321522845e+03, 1e-4),
        (
            "",
            "is=1e-9 bv=2 ibv=1e-6 nbv=3",
            -2.5,
            -6.2874607636e-04,
            1e-4,
        ),
        ("", "is=1e-14", -0.12, -1.2990337305e-13, 1e-4),
    ];
    for (instance, model, bias, expected, tolerance) in cases {
        let current = diode_current(SpiceDialect::BestAvailable, bias, instance, model);
        assert_rel_close(
            &format!("d1 {instance} ({model}) at {bias} V"),
            current,
            expected,
            tolerance,
        );
    }
}

/// Reverse biases and the current at each.
type Points<'a> = &'a [(f64, f64)];

/// An IBVL adds a second breakdown current, `IBVL*exp(-(V+BV)/(NBVL*Vt))`,
/// at every bias. It scales with AREA and M, NBVL defaults to 1, BV carries
/// its temperature law to it, and without a BV, or with a negative IBVL,
/// there is none. QSPICE takes both breakdown terms less their value at zero
/// bias, so a diode without a voltage carries no current however soft its
/// breakdown; LTspice's IBV term alone still drives 2.1e-8 A in the `soft`
/// card. The values are QSPICE's at `gmin=1e-20`.
#[test]
fn the_default_diode_adds_the_low_level_breakdown_as_qspice_does() {
    let low = "is=1e-14 bv=5 ibv=1m nbv=2 ibvl=1u nbvl=50";
    let low_tbv = "is=1e-14 bv=5 ibv=1m nbv=2 ibvl=1u nbvl=50 tbv1=1e-3 tnom=27";
    let default_nbvl = "is=1e-14 bv=5 ibvl=1u";
    let no_bv = "is=1e-14 ibv=1m nbv=2 ibvl=1u nbvl=50";
    let negative = "is=1e-14 bv=5 ibvl=-1u nbvl=50";
    let soft = "is=1e-14 bv=5 ibv=1u nbv=50";
    // (instance, model, temperature, [(bias, QSPICE current)])
    let cases: [(&str, &str, f64, Points<'_>); 11] = [
        (
            "",
            low,
            27.0,
            &[
                (-0.1, -1.558403455e-09),
                (0.001, 1.619609552e-11),
                (0.5, 9.882311633e-09),
                (2.0, 7.736182804e-08),
                (4.5, 7.218379584e-07),
                (5.0, 1.000979063e-03),
                (5.1, 6.912097111e-03),
            ],
        ),
        (
            "",
            low,
            125.0,
            &[(0.5, 1.925165159e-08), (4.5, 1.378552794e-06)],
        ),
        (
            "3",
            low,
            27.0,
            &[(0.5, 2.964693490e-08), (5.1, 2.073629133e-02)],
        ),
        (
            "m=2",
            low,
            27.0,
            &[(0.5, 1.976462327e-08), (5.1, 1.382419422e-02)],
        ),
        (
            "",
            low_tbv,
            125.0,
            &[(0.5, 1.469269715e-08), (5.1, 4.158470967e-06)],
        ),
        (
            "",
            default_nbvl,
            27.0,
            &[(4.5, 1.402360827e-14), (5.1, 4.776721773e-05)],
        ),
        (
            "",
            no_bv,
            27.0,
            &[(0.5, 1.000000496e-14), (5.1, 1.000005100e-14)],
        ),
        (
            "",
            negative,
            27.0,
            &[(0.5, 1.000000496e-14), (5.0, 1.000100000e-10)],
        ),
        (
            "",
            soft,
            27.0,
            &[
                (-0.1, -1.558403455e-09),
                (0.001, 1.619609552e-11),
                (0.5, 9.882311633e-09),
                (5.1, 1.059455979e-06),
            ],
        ),
        ("", soft, 125.0, &[(0.5, 1.925165159e-08)]),
        // LEVEL=2 is PSpice's name for the diode with these parameters.
        (
            "",
            "level=2 is=1e-14 bv=5 ibv=1m nbv=2 ibvl=1u nbvl=50",
            27.0,
            &[(0.5, 9.882311633e-09)],
        ),
    ];
    let at_reverse_bias = |instance: &str, model: &str, temperature: f64, reverse: f64| {
        let deck = format!(
            "* diode law\nv1 0 a {reverse}\nd1 a 0 dm {instance}\n.model dm d {model}\n\
             .temp {temperature}\n.options gmin=1e-20 abstol=1e-18 reltol=1e-6\n.op\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::BestAvailable))
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("op failed: {error}\n{deck}"))
            .branch_current_named("v1")
            .expect("v1 has a branch current")
            .abs()
            .copysign(reverse)
    };
    for (instance, model, temperature, points) in cases {
        for &(reverse, expected) in points {
            assert_rel_close(
                &format!("d1 {instance} ({model}) {reverse} V reverse at {temperature} C"),
                at_reverse_bias(instance, model, temperature, reverse),
                expected,
                1e-4,
            );
        }
        assert_eq!(
            at_reverse_bias(instance, model, temperature, 0.0),
            0.0,
            "d1 {instance} ({model}) carries a current at 0 V and {temperature} C"
        );
    }
}

/// ngspice matches BV to IBV, continues reverse bias with SPICE2's cubic
/// and defaults IBV to 1 mA (diosetup.c:56); its dialect keeps all three.
#[test]
fn the_ngspice_diode_keeps_matched_breakdown_and_its_cubic() {
    // (model, bias, ngspice-46 current)
    let cases = [
        ("is=1e-14 bv=5 ibv=1e-10", -5.165, -5.78770984515e-08),
        ("is=1e-14 bv=5 ibv=1e-10", -5.5, -2.44011187458e-02),
        ("is=1e-14 bv=5", -5.165, -5.89513418847e-01),
        ("is=1e-14 bv=5 ibv=1e-10", -0.12, -1.29865392317e-13),
    ];
    for (model, bias, expected) in cases {
        let current = diode_current(SpiceDialect::Ngspice, bias, "", model);
        assert_rel_close(
            &format!("d1 ({model}) at {bias} V"),
            current,
            expected,
            1e-9,
        );
    }
}

/// LTspice limits high injection as `cd*sqrt(IKF/(IKF+cd))`, the law Xyce
/// writes as `Inorm/sqrt(1+Inorm/IKF)`, on forward current alone. It adds
/// ISR after the knee, scales IKF with AREA and M and reads IK as IKF.
/// ngspice's `cd/(1+sqrt(cd/IKF))` stays in the ngspice dialect.
#[test]
fn the_default_diode_limits_high_injection_as_ltspice_does() {
    let model = "is=1e-14 ikf=1e-3";
    // (instance, model, bias, LTspice current)
    let cases = [
        ("", model, 0.5, 2.4824745780e-06),
        ("", model, 0.655, 7.0467408450e-04),
        ("", model, 0.8, 1.6426259783e-02),
        ("", model, 1.5, 1.2391836637e+04),
        (
            "",
            "is=1e-14 ikf=1e-3 isr=1e-10 nr=2",
            0.655,
            7.2339721707e-04,
        ),
        ("", "is=1e-14 ikf=1e-3 n=2", 1.31, 7.0467408516e-04),
        ("10", model, 0.655, 7.0467408391e-03),
        ("m=10", model, 0.655, 7.0467408391e-03),
        ("", "is=1e-14 ik=1e-3", 0.8, 1.6426259782e-02),
        ("", "is=1e-6 ikf=1e-5", 0.3, 1.0437709707e-03),
        ("", "is=1e-6 ikf=1e-5", -0.455, -1.0000004321e-06),
        (
            "",
            "is=1e-6 ikf=1e-5 bv=5 ibv=1e-10",
            -5.3,
            -1.1895683594e-05,
        ),
    ];
    for (instance, model, bias, expected) in cases {
        let current = diode_current(SpiceDialect::BestAvailable, bias, instance, model);
        assert_rel_close(
            &format!("d1 {instance} ({model}) at {bias} V"),
            current,
            expected,
            1e-4,
        );
    }
    // ngspice-46 on the same IS=1e-14, IKF=1e-3 diode.
    for (bias, expected) in [
        (0.655, 4.982932967494e-04),
        (0.8, 1.551419616215e-02),
        (1.5, 1.239233451897e+04),
    ] {
        let current = diode_current(SpiceDialect::Ngspice, bias, "", model);
        assert_rel_close(&format!("ngspice d1 at {bias} V"), current, expected, 1e-9);
    }
}

/// LTspice, like Xyce, scales BV by `1 + TBV1*dt + TBV2*dt^2`, with dt
/// measured from the model's TNOM, where ngspice reads TBV1 as its TCV,
/// `BV - TCV*dt`. With BV=5, TBV1=1e-3 and TBV2=1e-5, LTspice's breakdown
/// sits at 4.88945 V at -40 C, 5.21945 V at 60 C and 5.63145 V at 100 C.
#[test]
fn the_default_diode_scales_bv_with_tbv1_and_tbv2_as_ltspice_does() {
    let model = "is=1e-14 bv=5 ibv=1e-10 tbv1=1e-3 tbv2=1e-5";
    // (temperature, model, bias, LTspice current)
    let cases = [
        (-40.0, model, -5.0, -2.4532313656e-08),
        (60.0, model, -5.3, -1.6602435816e-09),
        (100.0, model, -5.8, -1.8989939531e-08),
        (
            100.0,
            "is=1e-14 bv=5 ibv=1e-10 tbv1=1e-3 tbv2=1e-5 tnom=50",
            -5.45,
            -1.0389358593e-09,
        ),
        (
            100.0,
            "is=1e-14 bv=5 ibv=1e-10 tbv1=-2e-3",
            -4.35,
            -1.2930218344e-09,
        ),
    ];
    for (temperature, model, bias, expected) in cases {
        let current = diode_current_at(SpiceDialect::BestAvailable, temperature, bias, "", model);
        assert_rel_close(
            &format!("d1 ({model}) at {bias} V and {temperature} C"),
            current,
            expected,
            1e-4,
        );
    }
    // ngspice-46 at 100 C: its BV is 5 - 1e-3*73 before matching.
    for (bias, expected) in [(-5.0, -8.28636383584e-10), (-5.2, -4.13951587158e-07)] {
        let current = diode_current_at(SpiceDialect::Ngspice, 100.0, bias, "", model);
        assert_rel_close(
            &format!("ngspice d1 at {bias} V and 100 C"),
            current,
            expected,
            1e-9,
        );
    }
}

/// LTspice has no LEVEL=3 diode, so a LEVEL=3 card keeps ngspice's law in
/// the default dialect: its breakdown knee is matched to IBV, which scales
/// with AREA. GF180MCU's dnwps card (typical corner) on 100 um^2 and 40 um
/// at 125 C draws 1.1185718e-4 A at -30.98 V in ngspice-46
/// (tests/gf180mcu/cases/diode_iv/dnwps_typical_A100_P40_T125.tsv), held
/// here to the reference's eight figures. Under LTspice's unmatched knee
/// the default dialect drew 2.13e-7 A there.
#[test]
fn a_level_3_diode_keeps_ngspices_breakdown_in_the_default_dialect() {
    let dnwps = "level=3 tref=25 is=2e-6 jsw=1e-12 ik=229050 vb=30.48 ibv=1e-3 ikr=0 \
                 n=0.99335 rs=2e-10 cj=2.2998e-4 cjp=7.2369e-10 pb=0.35175 php=0.37806 \
                 mj=0.14716 mjsw=0.19821 tlev=1 tlevc=1 trs=2.6028e-3 xti=3 cta=1.2309e-3 \
                 ctp=1.2111e-3 tpb=1.9414e-3 tphp=1.7152e-3 eg=1.17";
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
        let current = diode_current_at(dialect, 125.0, -30.98, "area=100p pj=40u", dnwps);
        assert_rel_close(
            &format!("{dialect:?} dnwps at -30.98 V and 125 C"),
            current,
            -1.1185718e-4,
            1e-7,
        );
    }
}
