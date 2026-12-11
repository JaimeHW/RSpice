//! Native diode validation against Cadence PSpice, ngspice 46, and Xyce 7.10.

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;
use rspice_core::solver::SimulationResult;

#[test]
fn diode_dc_preserves_resolved_currents_near_zero_bias() {
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
        config.convergence_config.gmin_target = 0.0;
        config.convergence_config.junction_gmin_target = 0.0;
        let engine = Engine::new(config);
        let nvt = 300.15
            * if dialect == SpiceDialect::Xyce {
                1.3806226e-23 / 1.6021918e-19
            } else {
                1.38064852e-23 / 1.6021766208e-19
            };
        for voltage in [-1e-20, 1e-20, -1e-200, 1e-200] {
            let deck=Netlist::parse(&format!("Small diode bias\nV1 anode 0 {voltage:e}\nD1 anode 0 DM\n.model DM D(IS=0.01)\n.end\n")).unwrap();
            let result = engine.run_dc_op(&deck).unwrap();
            let current = branch_current(&result, "V1");
            let expected = -0.01 / nvt;
            assert!(
                (current / voltage - expected).abs() < 2e-14 * expected.abs(),
                "{dialect:?}, {voltage:e}: {current:e}"
            );
            let diode = result.try_dc_observable_named("I(D1)").unwrap();
            assert!((diode / voltage + expected).abs() < 2e-14 * expected.abs());
        }
    }
}

#[test]
fn diode_charge_only_reactive_state_matches_the_analytic_rc_response() {
    // A reverse-biased M=0 junction has Q=CJO*V. With negligible IS, this
    // circuit is exactly an RC low-pass with no explicit capacitor. Checking
    // the entire waveform also checks phase and the startup charge history.
    let tau = 1e3 * 1e-9;
    let omega = std::f64::consts::TAU * 1e6;
    let ratio: f64 = omega * tau;
    let amplitude = 0.01 / (1.0 + ratio * ratio).sqrt();
    for method in ["trap", "gear"] {
        let netlist = Netlist::parse(&format!(
            "diode charge RC oracle\n\
             V1 in 0 SIN(-1 0.01 1meg)\n\
             R1 in out 1k\n\
             D1 out 0 dm\n\
             .model dm D(IS=1e-30 CJO=1n M=0 TT=0)\n\
             .options method={method}\n\
             .tran 1n 5u\n\
             .end\n"
        ))
        .expect("charge-only diode deck parses");
        let result = Engine::default()
            .run_tran(&netlist, 5e-6, 1e-9)
            .expect("charge-only diode transient converges");
        let output = result.try_voltage_waveform_named("OUT").unwrap();
        let mut max_error = 0.0_f64;
        for (&time, &voltage) in result.time.iter().zip(output) {
            let phase = omega * time;
            let expected = -1.0
                + 0.01 / (1.0 + ratio * ratio)
                    * (phase.sin() - ratio * phase.cos() + ratio * (-time / tau).exp());
            max_error = max_error.max((voltage - expected).abs());
        }
        assert!(
            max_error < amplitude * 0.002,
            "{method}: maximum charge waveform error {max_error:e}, amplitude {amplitude:e}"
        );
    }
}

fn branch_current(result: &SimulationResult, branch: &str) -> f64 {
    result
        .branch_current_named(branch)
        .unwrap_or_else(|| panic!("missing branch {branch} in {:?}", result.branch_names))
}

fn ac_branch_current(deck: &str, branch: &str, frequency: f64) -> rspice_core::Complex64 {
    let netlist = Netlist::parse(deck).expect("diode AC deck parses");
    let point = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[frequency])
        .expect("diode AC converges")
        .pop()
        .expect("one AC point");
    let index = point
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(branch))
        .unwrap_or_else(|| panic!("missing branch {branch} in {:?}", point.branch_names));
    point.currents[index]
}

fn op_branch_current(dialect: SpiceDialect, model_tail: &str, voltage: f64) -> f64 {
    let deck = format!(
        "* diode high-injection knee oracle\n\
         .options gmin=0\n\
         V1 anode 0 {voltage:.15e}\n\
         D1 anode 0 DK\n\
         .model DK D(IS=1e-14 N=1 RS=0 CJO=0 {model_tail})\n\
         .op\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("diode deck parses");
    let mut config = SimulationConfig::default().with_spice_dialect(dialect);
    // Isolate the model-card high-injection knee from RSpice's internal
    // nodal conditioning floor; the deck already sets junction GMIN to zero.
    config.convergence_config.gmin_target = 0.0;
    let result = Engine::new(config)
        .run_dc_op(&netlist)
        .expect("diode op converges");
    branch_current(&result, "v1")
}

/// A Verilog-A junction limited by the built-in `"pnjlim"` selector converges
/// to the operating point of the native diode beside it, 100 V through 1 ohm:
/// the limiter shapes the Newton path, not the answer. In the default dialect
/// the module's `$vt` and the native diode read the same pair, QSPICE's
/// CODATA 2018, so both halves solve 100 - v = IS*(exp(v/Vt) - 1) at 300.15 K.
/// Its root under ngspice-46's CODATA 2014 pair, 0.952651173694348, is
/// ngspice 46's own v(s2) at reltol=1e-12, 0.9526511736943477; under CODATA
/// 2018 it is 0.952651496962518.
#[cfg(feature = "veriloga")]
#[test]
fn veriloga_pnjlim_diode_converges_to_the_native_diode_operating_point() {
    let directory = std::env::temp_dir().join(format!("rspice_pnjlim_{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("create the module directory");
    let path = directory.join("dl14.va");
    std::fs::write(
        &path,
        r#"`include "disciplines.vams"
module dl14(a, c); inout a, c; electrical a, c; parameter real is = 1e-14;
real vd, vt, vcrit;
analog begin
  vt = $vt;
  vcrit = vt * ln(vt / (1.41421356237 * is));
  vd = $limit(V(a, c), "pnjlim", vt, vcrit);
  I(a, c) <+ is * (exp(vd / vt) - 1);
end
endmodule
"#,
    )
    .expect("write the limited diode");
    let deck = format!(
        "* pnjlim diode beside the native one\n\
         .va \"{}\" dl14\n\
         v1 s 0 100\n\
         r1 s a 1\n\
         x1 a 0 dl14\n\
         r2 s s2 1\n\
         d1 s2 0 dm\n\
         .model dm d is=1e-14\n\
         .op\n\
         .end\n",
        path.display().to_string().replace('\\', "/")
    );
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&Netlist::parse(&deck).expect("deck parses"));
    let _ = std::fs::remove_dir_all(&directory);
    let result = result.expect("the limited diode converges");
    let voltage = |name: &str| {
        result
            .try_voltage_named(name)
            .unwrap_or_else(|| panic!("missing node {name}"))
    };
    assert_close("pnjlim VA diode", voltage("a"), voltage("s2"), 1e-9, 0.0);
    assert_close("native diode", voltage("s2"), 0.952651496962518, 1e-9, 0.0);
}

/// A Verilog-A diode's `$vt`, and `$vt(T)`, read the pair the dialect's
/// simulator compiles Verilog-A with. In the default and Xyce dialects that is
/// the pair the native diode beside it reads (CODATA 2018; Xyce's
/// `CONSTKoverQ`, which its ADMS models' `adms_vt` reads), so the two carry
/// one current. ngspice runs Verilog-A as OSDI models OpenVAF compiled, whose
/// `$vt` reads CODATA 2010 (`hir_lower/src/expr.rs`), not ngspice's own
/// CODATA 2014: there each half carries its own pair's current, and the
/// Verilog-A one carries 6.4e-6 less.
#[cfg(feature = "veriloga")]
#[test]
fn a_verilog_a_diodes_vt_reads_its_dialects_pair_beside_the_native_diode() {
    let directory = std::env::temp_dir().join(format!("rspice_vt_dialect_{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("create the module directory");
    let write = |name: &str, vt: &str| {
        let path = directory.join(format!("{name}.va"));
        std::fs::write(
            &path,
            format!(
                "`include \"disciplines.vams\"\n\
                 module {name}(a, c); inout a, c; electrical a, c; parameter real is = 1e-14;\n\
                 analog I(a, c) <+ is * (exp(V(a, c) / {vt}) - 1);\n\
                 endmodule\n"
            ),
        )
        .expect("write the diode");
        path.display().to_string().replace('\\', "/")
    };
    let vt = write("dvt", "$vt");
    let vt_of_t = write("dvtt", "$vt($temperature)");
    let readout = directory.join("vtout.va");
    std::fs::write(
        &readout,
        "`include \"disciplines.vams\"\n\
         module vtout(o, p); inout o, p; electrical o, p;\n\
         analog begin V(o) <+ $vt; V(p) <+ $vt(400.0); end\n\
         endmodule\n",
    )
    .expect("write the readout");
    let deck = format!(
        "* Verilog-A diodes beside the native one\n\
         .options gmin=0\n\
         .va \"{vt}\" dvt\n\
         .va \"{vt_of_t}\" dvtt\n\
         .va \"{}\" vtout\n\
         v1 a 0 0.7\n\
         x1 a 0 dvt\n\
         v2 b 0 0.7\n\
         x2 b 0 dvtt\n\
         v3 c 0 0.7\n\
         d1 c 0 dm\n\
         .model dm d is=1e-14\n\
         x3 o p vtout\n\
         .op\n\
         .end\n",
        readout.display().to_string().replace('\\', "/")
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let results = [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ]
    .map(|dialect| {
        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
        config.convergence_config.gmin_target = 0.0;
        config.convergence_config.junction_gmin_target = 0.0;
        (dialect, Engine::new(config).run_dc_op(&netlist))
    });
    let _ = std::fs::remove_dir_all(&directory);
    let current = |vt: f64| 1e-14 * ((0.7 / vt).exp() - 1.0);
    for (dialect, result) in results {
        let result = result.unwrap_or_else(|err| panic!("{dialect:?}: {err}"));
        // The pair each half reads, written out rather than taken from the
        // dialect, so a dialect that hands Verilog-A the wrong one fails.
        let (verilog_a, native) = match dialect {
            SpiceDialect::BestAvailable => (1.380649e-23 / 1.602176634e-19, None),
            SpiceDialect::Ngspice => (
                1.3806488e-23 / 1.602176565e-19,
                Some(1.38064852e-23 / 1.6021766208e-19),
            ),
            SpiceDialect::Xyce => (1.3806226e-23 / 1.6021918e-19, None),
        };
        let native = native.unwrap_or(verilog_a);
        let label = |what: &str| format!("{dialect:?} {what}");
        for (name, branch) in [("$vt diode", "v1"), ("$vt($temperature) diode", "v2")] {
            assert_close(
                &label(name),
                -branch_current(&result, branch),
                current(300.15 * verilog_a),
                1e-12,
                0.0,
            );
        }
        assert_close(
            &label("native diode"),
            -branch_current(&result, "v3"),
            current(300.15 * native),
            1e-12,
            0.0,
        );
        if dialect == SpiceDialect::Ngspice {
            let apart = branch_current(&result, "v1") / branch_current(&result, "v3") - 1.0;
            // OpenVAF's k/q is 2.4e-7 above ngspice's, so its diode carries
            // exp(-27 * 2.4e-7) of the native one's current.
            assert!(
                (-7e-6..-6e-6).contains(&apart),
                "OpenVAF's pair against ngspice's: {apart:e}"
            );
        } else {
            assert_close(
                &label("VA beside native"),
                branch_current(&result, "v1"),
                branch_current(&result, "v3"),
                1e-12,
                0.0,
            );
        }
        let voltage = |name: &str| {
            result
                .try_voltage_named(name)
                .unwrap_or_else(|| panic!("missing node {name}"))
        };
        assert_close(&label("$vt"), voltage("o"), 300.15 * verilog_a, 1e-15, 0.0);
        assert_close(
            &label("$vt(400)"),
            voltage("p"),
            400.0 * verilog_a,
            1e-15,
            0.0,
        );
    }
}

fn assert_close(label: &str, got: f64, expected: f64, rel_tol: f64, abs_tol: f64) {
    let abs = (got - expected).abs();
    let tol = abs_tol.max(rel_tol * expected.abs().max(got.abs()));
    assert!(
        abs <= tol,
        "{label}: rspice={got:.12e} reference={expected:.12e} abs={abs:.3e} tol={tol:.3e}"
    );
}

/// The default dialect's IKF follows LTspice's law instead; its pins are in
/// `diode_ltspice_junction_law.rs`.
#[test]
fn diode_ikf_limits_forward_high_injection_current_like_ngspice46() {
    // ngspice-46, same one-diode .op deck, `IKF=1e-3`:
    // i(V1) = -1.551419616134975e-02.  Without the high-injection knee
    // rolloff this bias point is -2.708299612085749e-01 A.
    assert_close(
        "IKF-limited diode source current",
        op_branch_current(SpiceDialect::Ngspice, "IKF=1e-3", 0.8),
        -1.551_419_616_134_975e-2,
        2.0e-8,
        1.0e-10,
    );
}

/// ngspice-46 prints `Warning: ... IKF too small - model effect disabled!`
/// and returns the no-knee current for this vendor-model corner. LTspice
/// 17.2.4, which the default dialect follows, limits by it however small:
/// i(V1) = -5.204020863627597e-94 with GMIN=0. That current goes as
/// exp(V/(2*N*Vt)), 15.5 thermal voltages here, so the two tools' thermal
/// voltages, 1.4e-6 apart, bound the agreement at 2.2e-5.
#[test]
fn diode_tiny_ikf_is_disabled_like_ngspice46() {
    assert_close(
        "tiny IKF disabled diode source current",
        op_branch_current(SpiceDialect::Ngspice, "IKF=1e-186", 0.8),
        -2.708_299_612_085_749e-1,
        2.0e-8,
        1.0e-10,
    );
    assert_close(
        "tiny IKF default diode source current",
        op_branch_current(SpiceDialect::BestAvailable, "IKF=1e-186", 0.8),
        -5.204_020_863_627_597e-94,
        1.0e-4,
        0.0,
    );
}

#[test]
fn diode_ik_alias_limits_forward_high_injection_current_like_ngspice46() {
    assert_close(
        "IK alias-limited diode source current",
        op_branch_current(SpiceDialect::Ngspice, "IK=1e-3", 0.8),
        -1.551_419_616_134_975e-2,
        2.0e-8,
        1.0e-10,
    );
}

/// Neither LTspice 17.2.4 ("Unrecognized parameter \"ikr\" -- ignored")
/// nor Xyce 7.10 has IKR, so the default dialect applies ngspice's reverse
/// knee, `cd/(1+sqrt(cd/-IKR))` (dioload.c:496-501), to its own junction:
/// LTspice's reverse current at -0.2 V, 9.9956164043683e-15 A, where
/// ngspice's cubic continuation draws 9.970924740527615e-15 A.
#[test]
fn diode_ikr_limits_reverse_high_injection_current_like_ngspice46() {
    // ngspice-46, same one-diode .op deck, `IKR=1e-14` at Vd=-0.2:
    // i(V1) = 4.989091488361717e-15.
    assert_close(
        "IKR-limited diode source current",
        op_branch_current(SpiceDialect::Ngspice, "IKR=1e-14", -0.2),
        4.989_091_488_361_717e-15,
        2.0e-6,
        1.0e-20,
    );
    let ltspice: f64 = 9.995_616_404_368_3e-15;
    assert_close(
        "IKR-limited default diode source current",
        op_branch_current(SpiceDialect::BestAvailable, "IKR=1e-14", -0.2),
        ltspice / (1.0 + (ltspice / 1e-14).sqrt()),
        2.0e-6,
        1.0e-20,
    );
}

/// ngspice-46 (`dio.c:121` aliases tbv1 to TCV; `diotemp.c:212` shifts
/// BV - TCV*dT at TLEV=0), `set numdgt=12`: i(v1) = -1.29022027334e-05,
/// i(v2) = -1.81695935822e-02. LTspice 17.2.4, which the default dialect
/// follows, scales BV*(1 + TBV1*dT) as Xyce does, which leaves both points
/// out of breakdown: i(v1) = -1.087125212794629e-09, i(v2) =
/// -1.087375466881523e-09. That is the saturation current at 127 C, which
/// carries EG/Vt*(T/TNOM - 1) = 10.7 thermal voltages, so the two tools'
/// thermal voltages, 1.4e-6 apart, bound the agreement at 1.5e-5.
#[test]
fn diode_tbv1_is_ngspices_tcv_in_the_ngspice_dialect() {
    let deck = "diode tbv1 breakdown temperature\n\
                .temp 127\n\
                v1 0 a dc 9.75\n\
                v2 0 b dc 10\n\
                d1 a 0 dz\n\
                d2 b 0 dz\n\
                .model dz d(is=1e-14 bv=10 ibv=1m tbv1=1e-3)\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("TBV1 deck parses");
    for (dialect, expected, tolerance) in [
        (
            SpiceDialect::Ngspice,
            [-1.290_220_273_34e-5, -1.816_959_358_22e-2],
            1.0e-6,
        ),
        (
            SpiceDialect::BestAvailable,
            [-1.087_125_212_794_629e-9, -1.087_375_466_881_523e-9],
            1.0e-4,
        ),
    ] {
        let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&netlist)
            .expect("TBV1 deck converges");
        for (branch, expected) in ["v1", "v2"].into_iter().zip(expected) {
            assert_close(
                &format!("{dialect:?} i({branch})"),
                branch_current(&result, branch),
                expected,
                tolerance,
                0.0,
            );
        }
    }
}

#[test]
fn diode_rsw_puts_the_sidewall_behind_its_own_resistance_like_ngspice46() {
    // ngspice-46 (`set numdgt=12`): RSW gives the sidewall a private node
    // (diosetup.c:396-408) behind RSW/(PJ*M), scaled by the RS temperature
    // polynomial (diotemp.c:262-268). The sidewall then limits, conducts and
    // stores charge on its own voltage and has no breakdown arm
    // (dioload.c:360, 451), while the bottom keeps RS, TT and breakdown.
    // Without RSW, d2 is d1: -1.32377159496e-02 A.
    let deck = "* diode RSW sidewall resistance\n\
                .options reltol=1e-7 abstol=1e-18 vntol=1e-10\n\
                .temp 60\n\
                v1 a1 0 dc 0.8\n\
                d1 a1 0 m1 pj=10\n\
                v2 a2 0 dc 0.8\n\
                d2 a2 0 m2 pj=10\n\
                v3 a3 0 dc 0.7 ac 1\n\
                d3 a3 0 m3 pj=4 area=2 m=3\n\
                v4 a4 0 dc -6\n\
                d4 a4 0 m4 pj=10\n\
                .model m1 d(is=1e-14 jsw=1e-14 ns=1.2 rs=10)\n\
                .model m2 d(is=1e-14 jsw=1e-14 ns=1.2 rs=10 rsw=100)\n\
                .model m3 d(is=1e-14 jsw=1e-13 ns=1.3 rs=5 rsw=50 cjo=1p cjsw=2p tt=1n trs=1e-3 ikp=1e-3)\n\
                .model m4 d(is=1e-14 jsw=1e-12 ns=1.2 rs=10 rsw=100 bv=5 ibv=1u)\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("RSW deck parses");
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::BestAvailable] {
        let config = SimulationConfig::default().with_spice_dialect(dialect);
        let result = Engine::new(config.clone())
            .run_dc_op(&netlist)
            .expect("RSW deck converges");
        // The ngspice dialect reads ngspice's own CODATA 2014 pair, and its
        // forward rows meet ngspice's to 3e-12. The default dialect reads
        // QSPICE's CODATA 2018, which moves them by up to 4e-6. d4, in
        // breakdown, stands 2e-6 off ngspice's even with the pair matched,
        // which is the floor its row keeps.
        let rel_tol: f64 = if dialect == SpiceDialect::Ngspice {
            1.0e-6
        } else {
            2.0e-5
        };
        // d4 is in breakdown, which the default dialect takes from LTspice
        // 17.2.4 (no IBV matching): 6.805287012236533e-2 A. LTspice has no
        // JSW or PJ, but d4's sidewall carries about 1e-11 A of that.
        let breakdown = if dialect == SpiceDialect::Ngspice {
            5.100_516_849_799e-2
        } else {
            6.805_287_012_236_533e-2
        };
        for (branch, expected, tolerance) in [
            ("v1", -1.323_771_594_96e-2, rel_tol),
            ("v2", -2.006_922_698_41e-2, rel_tol),
            ("v3", -5.259_210_586_26e-2, rel_tol),
            ("v4", breakdown, rel_tol.max(5.0e-6)),
        ] {
            assert_close(
                &format!("{dialect:?} i({branch})"),
                branch_current(&result, branch),
                expected,
                tolerance,
                0.0,
            );
        }
        let point = Engine::new(config)
            .run_ac(&netlist, &[1.0e6])
            .expect("RSW AC converges")
            .pop()
            .expect("one AC point");
        let index = point
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("v3"))
            .expect("v3 branch");
        let expected = rspice_core::Complex64::new(-7.425_731_010_88e-1, -1.903_478_490_23e-3);
        assert!(
            (point.currents[index] - expected).norm() <= rel_tol * expected.norm(),
            "{dialect:?} AC i(v3): {} against ngspice {expected}",
            point.currents[index]
        );
    }
}

#[test]
fn diode_rsw_split_presents_one_device_carrying_the_whole_anode_current() {
    // ngspice-46 (`set numdgt=12`) on the DC deck: i(v2) = -1.29792187492e-02,
    // @d2[vd] = 7.115109978507e-01, @d2[gd] = 3.421197992556e-01 and the
    // bottom-junction @d2[id] = 8.848900214927e-03, so the RSW sidewall
    // carries the remaining 4.1303185342e-03 A. RSpice reports D2 as the
    // one authored device: I(D2) and its ID are the whole anode current,
    // and the sidewall junction rides along as D2's VDSW/IDSW/GDSW/CDSW.
    let card = ".model m2 d(is=1e-14 jsw=1e-14 ns=1.2 rs=10 rsw=100 cjo=1p cjsw=2p)\n";
    let dc = format!(
        "* RSW presentation\n\
         .options reltol=1e-7 abstol=1e-18 vntol=1e-10\n\
         v2 a2 0 dc 0.8\n\
         d2 a2 0 m2 pj=10\n\
         {card}.end\n"
    );
    let total = 1.297_921_874_92e-2;
    let bottom = 8.848_900_214_927e-3;
    let netlist = Netlist::parse(&dc).expect("RSW deck parses");
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    let (result, report) = engine
        .run_dc_op_with_report(&netlist)
        .expect("RSW deck converges");
    assert_close("i(v2)", branch_current(&result, "v2"), -total, 1.0e-6, 0.0);
    let observable = |name: &str| {
        result
            .try_dc_observable_named(name)
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    assert_close("I(D2)", observable("I(D2)"), total, 1.0e-6, 0.0);
    assert!(
        result.try_dc_observable_named("I(D2.__sw)").is_none(),
        "the split sidewall must not publish a current of its own"
    );
    assert!(
        report
            .entries
            .iter()
            .all(|entry| !entry.name.to_ascii_lowercase().starts_with("d2.")),
        "the split sidewall must not appear as a device: {:?}",
        report.entries
    );
    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("d2"))
        .expect("D2 operating point");
    let field = |name: &str| {
        entry
            .params
            .iter()
            .find(|(parameter, _)| *parameter == name)
            .unwrap_or_else(|| panic!("D2 is missing {name}: {entry:?}"))
            .1
    };
    assert_close("D2 id", field("id"), total, 1.0e-6, 0.0);
    assert_close("D2 idsw", field("idsw"), total - bottom, 1.0e-6, 0.0);
    assert_close("D2 vd", field("vd"), 7.115_109_978_507e-1, 1.0e-6, 0.0);
    assert_close("D2 gd", field("gd"), 3.421_197_992_556e-1, 1.0e-6, 0.0);
    for parameter in ["id", "idsw", "vdsw", "gdsw", "cdsw"] {
        assert_eq!(
            result.try_dc_observable_named(&format!("D2:{parameter}")),
            Some(field(parameter)),
            "D2:{parameter} must read the folded report"
        );
    }

    // Transient: the derived I(D2) and the reported ID stay the whole anode
    // current, displacement included, so KCL holds against the source.
    let tran = format!(
        "* RSW presentation transient\n\
         .options reltol=1e-7 abstol=1e-18 vntol=1e-10\n\
         v2 a2 0 dc 0.8 sin(0.8 0.05 10meg)\n\
         d2 a2 0 m2 pj=10\n\
         {card}.tran 1n 200n\n\
         .save i(v2) i(d2) @d2[id] @d2[idsw]\n\
         .end\n"
    );
    let netlist = Netlist::parse(&tran).expect("RSW transient deck parses");
    let tran = engine
        .run_tran(&netlist, 2.0e-7, 1.0e-9)
        .expect("RSW transient converges");
    let source = tran.try_branch_current_waveform_named("v2").unwrap();
    let diode = tran
        .try_branch_current_waveform_named("d2")
        .expect("derived I(D2) waveform");
    let reported = tran
        .try_device_op_waveform_named("d2", "id")
        .expect("@d2[id] waveform");
    let sidewall = tran
        .try_device_op_waveform_named("d2", "idsw")
        .expect("@d2[idsw] waveform");
    let peak = source
        .iter()
        .fold(0.0_f64, |peak, value| peak.max(value.abs()));
    for (index, &supplied) in source.iter().enumerate() {
        for (label, value) in [("I(D2)", diode[index]), ("@d2[id]", reported[index])] {
            assert!(
                (value + supplied).abs() <= 1.0e-6 * peak,
                "{label} at sample {index}: {value:e} against the anode current {:e}",
                -supplied
            );
        }
        assert!(
            sidewall[index] > 0.0 && sidewall[index] < reported[index],
            "@d2[idsw] at sample {index}: {:e} of {:e}",
            sidewall[index],
            reported[index]
        );
    }
}

fn isr_reverse_branch_current(dialect: SpiceDialect, voltage: f64) -> f64 {
    let deck = format!(
        "* diode ISR/NR dialect oracle\n\
         .options gmin=0\n\
         V1 anode 0 {voltage:.15e}\n\
         D1 anode 0 DM\n\
         .model DM D(IS=1e-30 N=1.0136 RS=0 CJO=0 M=.55916 VJ=1.0542 ISR=564.09e-9 NR=4.9950)\n\
         .op\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("ISR dialect deck parses");
    let mut config = SimulationConfig::default().with_spice_dialect(dialect);
    config.convergence_config.gmin_target = 0.0;
    let result = Engine::new(config)
        .run_dc_op(&netlist)
        .expect("ISR dialect operating point converges");
    branch_current(&result, "v1")
}

fn pspice_recombination_current(vd: f64) -> f64 {
    let vt = (1.38064852e-23 / 1.6021766208e-19) * 300.15;
    let isr = 564.09e-9;
    let nr = 4.9950;
    let vj = 1.0542;
    let grading = 0.55916;
    let irec = isr * ((vd / (nr * vt)).exp() - 1.0);
    let kgen = ((1.0 - vd / vj).powi(2) + 0.005).powf(grading / 2.0);
    irec * kgen
}

#[test]
fn diode_isr_reverse_current_keeps_pspice_ngspice_and_xyce_semantics_distinct() {
    let vd = -10.0;
    let pspice_expected = -pspice_recombination_current(vd);
    assert_close(
        "best-available PSpice ISR reverse current",
        isr_reverse_branch_current(SpiceDialect::BestAvailable, vd),
        pspice_expected,
        2.0e-10,
        1.0e-18,
    );

    let vt = (1.38064852e-23 / 1.6021766208e-19) * 300.15;
    let ngspice_boundary = -3.0 * 1.0136 * vt;
    let ngspice_expected = -pspice_recombination_current(ngspice_boundary);
    assert_close(
        "explicit ngspice ISR reverse-current clamp",
        isr_reverse_branch_current(SpiceDialect::Ngspice, vd),
        ngspice_expected,
        2.0e-10,
        1.0e-18,
    );

    assert_close(
        "explicit Xyce ISR reverse-current omission",
        isr_reverse_branch_current(SpiceDialect::Xyce, vd),
        1.0e-30,
        0.0,
        1.0e-28,
    );
}

#[test]
fn diode_grading_above_one_retains_reverse_bias_capacitance_like_ngspice46() {
    let frequency = 1.0e6;
    let deck = "* M > 1 diode depletion-capacitance oracle\n\
                V1 anode 0 DC -4 AC 1\n\
                D1 anode 0 DM\n\
                .model DM D(IS=1e-14 N=1 RS=0 CJO=463.53p VJ=9.99 M=1.2861 TT=0 TNOM=25)\n\
                .temp 25\n\
                .end\n";
    let current = ac_branch_current(deck, "V1", frequency);
    let capacitance = current.im.abs() / (std::f64::consts::TAU * frequency);
    let expected = 463.53e-12 * (1.0_f64 + 4.0 / 9.99).powf(-1.2861);

    assert_close(
        "M > 1 reverse-bias capacitance",
        capacitance,
        expected,
        2.0e-10,
        1.0e-21,
    );
}

/// A diode across a negative resistance has two DC roots: the junction's
/// low-forward-bias root and a deeply reverse-biased one where the reverse
/// saturation current balances the same line. Which root the solve reports is
/// exactly what the `OFF` instance keyword is there to decide.
fn negative_resistance_bistable_deck(off: bool) -> String {
    format!(
        "* diode bistable steered by the OFF keyword\n\
         vs vs 0 dc -0.3\n\
         rn n vs -1k\n\
         d1 n 0 dmod{}\n\
         .model dmod D(IS=1e-3 N=1)\n\
         .op\n\
         .end\n",
        if off { " OFF" } else { "" }
    )
}

fn op_node_voltage(deck: &str, node: &str) -> f64 {
    let netlist = Netlist::parse(deck).expect("diode deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("diode bistable operating point converges");
    result
        .try_voltage_named(node)
        .unwrap_or_else(|| panic!("missing voltage for node {node}"))
}

#[test]
fn diode_off_keyword_selects_the_bistable_operating_point_branch() {
    // dioload.c evaluates an OFF instance at exactly vd = 0 on MODEINITJCT, in
    // every compatibility mode, which lands this network on its forward root.
    // ngspice-46 reports v(n) = 6.923413e-03 there. An instance whose IS is
    // large enough for the pnjlim reference to still conduct is where that
    // differs from merely limiting the raw bias against zero, and a simulator
    // that drops the keyword reports the reverse root near -1.3 V instead.
    let off_root = op_node_voltage(&negative_resistance_bistable_deck(true), "n");
    assert_close(
        "OFF diode bistable v(n)",
        off_root,
        6.923_413e-3,
        1.0e-5,
        0.0,
    );
}

/// The same network at a default saturation current, where `tVcrit` is a
/// three-quarter-volt forward bias rather than the 75 mV a milliamp `IS`
/// gives. Here the two MODEINITJCT arms land on genuinely different roots, so
/// the deck reads the startup bias directly rather than inferring it.
fn standard_bistable_deck(off: bool) -> String {
    format!(
        "* diode bistable steered by the MODEINITJCT startup bias\n\
         vs vs 0 dc -1.5\n\
         rn n vs -1k\n\
         d1 n 0 dmod{}\n\
         .model dmod D(IS=1e-14 N=1)\n\
         .op\n\
         .end\n",
        if off { " OFF" } else { "" }
    )
}

#[test]
fn diode_startup_bias_selects_the_bistable_operating_point_branch() {
    // Both roots are genuine equilibria of this network: the junction's
    // forward root near 0.68 V, and the one where the resistor line meets the
    // reverse saturation current a hair below the supply. Which one a solve
    // reports is decided entirely by where dioload.c's MODEINITJCT arms open
    // the junction — `vd = tVcrit` (dioload.c:162-166) for an unmarked
    // instance, `vd = 0` (dioload.c:158-161) for one the deck marked OFF.
    //
    // ngspice-46 reports v(n) = 6.752190e-01 and -1.50000e+00 respectively.
    // A simulator that instead limits a zero-referenced raw bias opens both
    // instances at cutoff and reports the reverse root for both, which makes
    // the unmarked diode's operating point disagree with every other SPICE.
    let unmarked = op_node_voltage(&standard_bistable_deck(false), "n");
    assert_close(
        "unmarked diode bistable v(n)",
        unmarked,
        6.752_190e-1,
        1.0e-5,
        0.0,
    );

    let off = op_node_voltage(&standard_bistable_deck(true), "n");
    assert_close("OFF diode bistable v(n)", off, -1.5, 1.0e-6, 1.0e-9);
}

#[test]
fn diode_xyce_high_injection_matches_current_and_ac_charge_oracles() {
    // Xyce 7.10 N_DEV_Diode.C: Inorm*Khi, Khi=sqrt(IKF/(IKF+Inorm)).
    // Its GMIN contribution is inside Inorm, before the injection factor.
    let vt: f64 = 300.15 * 1.380_622_6e-23 / 1.602_191_8e-19;
    for gmin in [0.0, 1e-3] {
        for ratio in [1.0_f64, 0.01, 100.0] {
            let voltage = vt * (1.0 + ratio * 1e-3 / 1e-14).ln();
            let normal = 1e-14 * (voltage / vt).exp_m1() + gmin * voltage;
            let normal_g = 1e-14 * (voltage / vt).exp() / vt + gmin;
            let r = normal / 1e-3;
            let expected_i = normal / (1.0 + r).sqrt();
            let expected_g = normal_g * (1.0 + 0.5 * r) / (1.0 + r).powf(1.5);
            let deck = Netlist::parse(&format!("Xyce high injection\nV1 n 0 DC {voltage:.17e} AC 1\nD1 n 0 dm\n.model dm D(IS=1e-14 N=1 IKF=1m CJO=0 TT=2n)\n.options GMIN={gmin:.17e} RELTOL=1e-8 ABSTOL=1e-15 VNTOL=1e-12\n.end\n")).unwrap();
            let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
            config.convergence_config.gmin_target = 0.0;
            let engine = Engine::new(config);
            let point = engine.run_dc_op(&deck).unwrap();
            let source_i = -branch_current(&point, "v1");
            let observed_i = point.try_dc_observable_named("I(D1)").unwrap();
            assert!(
                (source_i - expected_i).abs() < 1e-14 + 1e-9 * expected_i.abs(),
                "GMIN={gmin:e} ratio={ratio}: source {source_i:e}, expected {expected_i:e}"
            );
            assert!(
                (observed_i - expected_i).abs() < 1e-14 + 1e-9 * expected_i.abs(),
                "GMIN={gmin:e} ratio={ratio}: I(D1)={observed_i:e}, expected {expected_i:e}"
            );
            for frequency in [1e6, 1e9] {
                let result = engine.run_ac(&deck, &[frequency]).unwrap();
                let index = result[0]
                    .branch_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case("v1"))
                    .unwrap();
                let current = -result[0].currents[index];
                let susceptance = std::f64::consts::TAU * frequency * 2e-9 * expected_g;
                assert!(
                    (current.re - expected_g).abs() < 1e-13 + 1e-9 * expected_g.abs(),
                    "AC GMIN={gmin:e} ratio={ratio}: {current:?}, expected G={expected_g:e}"
                );
                assert!((current.im - susceptance).abs() < 1e-13 + 1e-9 * susceptance.abs());
            }
        }
    }
}

#[test]
fn diode_xyce_injection_keeps_recombination_and_sidewall_outside_the_knee() {
    let vt: f64 = 300.15 * 1.380_622_6e-23 / 1.602_191_8e-19;
    for separate in [false, true] {
        for gmin in [0.0, 1e-3] {
            let v: f64 = 0.67;
            let isat = if separate { 1e-14 } else { 1e-14 + 2.0 * 3e-14 };
            let nvt = 1.1 * vt;
            let normal = isat * (v / nvt).exp_m1() + gmin * v;
            let normal_g = isat * (v / nvt).exp() / nvt + gmin;
            let ratio = normal / 1e-3;
            let mut expected_i = normal / (1.0 + ratio).sqrt();
            let mut expected_g = normal_g * (1.0 + 0.5 * ratio) / (1.0 + ratio).powf(1.5);
            let rec = 1e-10 * (v / (2.0 * vt)).exp_m1();
            let rec_g = 1e-10 * (v / (2.0 * vt)).exp() / (2.0 * vt);
            let base = (1.0 - v).powi(2) + 0.005;
            let generation = base.powf(0.25);
            let generation_g = -0.5 * (1.0 - v) * base.powf(-0.75);
            expected_i += rec * generation;
            expected_g += rec_g * generation + rec * generation_g;
            if separate {
                expected_i += 6e-14 * (v / (1.3 * vt)).exp_m1();
                expected_g += 6e-14 * (v / (1.3 * vt)).exp() / (1.3 * vt);
            }
            let sidewall = if separate { "NS=1.3" } else { "" };
            let deck = Netlist::parse(&format!("Xyce composite diode\nV1 n 0 DC {v} AC 1\nD1 n 0 dm PJ=2\n.model dm D(IS=1e-14 N=1.1 IKF=1m ISR=1e-10 NR=2 JSW=3e-14 {sidewall} VJ=1 M=.5 CJO=0 TT=2n)\n.options GMIN={gmin:e} RELTOL=1e-8 ABSTOL=1e-15 VNTOL=1e-12\n.end\n")).unwrap();
            let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
            config.convergence_config.gmin_target = 0.0;
            let engine = Engine::new(config);
            let point = engine.run_dc_op(&deck).unwrap();
            for current in [
                -branch_current(&point, "v1"),
                point.try_dc_observable_named("I(D1)").unwrap(),
            ] {
                assert!(
                    (current - expected_i).abs() < 1e-14 + 1e-9 * expected_i.abs(),
                    "NS={separate} GMIN={gmin}: {current:e} vs {expected_i:e}"
                );
            }
            let result = engine.run_ac(&deck, &[1e6]).unwrap();
            let index = result[0]
                .branch_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("v1"))
                .unwrap();
            let actual = -result[0].currents[index];
            assert!((actual.re - expected_g).abs() < 1e-13 + 1e-9 * expected_g.abs());
            let expected_c = std::f64::consts::TAU * 1e6 * 2e-9 * expected_g;
            assert!((actual.im - expected_c).abs() < 1e-13 + 1e-9 * expected_c.abs());
        }
    }
}

#[test]
fn diode_xyce_tikf_controls_temperature_resolved_current_and_charge() {
    // Xyce 7.10 updateTemperature resolves tIKF before evaluating F/G/TT.
    for (temperature, nominal, coefficient) in [
        (127.0, 27.0, 0.01),
        (-23.0, 27.0, 0.01),
        (27.0, 27.0, 0.01),
        (127.0, 27.0, -0.005),
        (127.0, 27.0, -0.01),
        (127.0, 27.0, -0.02),
        (77.0, 77.0, 0.02),
        (127.0, 77.0, 0.02),
        (127.0, 27.0, 0.0),
    ] {
        let vt = (temperature + 273.15) * 1.380_622_6e-23 / 1.602_191_8e-19;
        let ratio: f64 = (temperature + 273.15) / (nominal + 273.15);
        let saturation = 1e-14 * ((ratio - 1.0) * 1.11 / vt + 3.0 * ratio.ln()).exp();
        let voltage = vt * (1.0_f64 + 1e-3 / saturation).ln();
        let knee = 1e-3 * (1.0 + coefficient * (temperature - nominal));
        for gmin in [0.0, 1e-3] {
            let normal = saturation * (voltage / vt).exp_m1() + gmin * voltage;
            let normal_g = saturation * (voltage / vt).exp() / vt + gmin;
            let (expected_i, expected_g) = if knee > 0.0 {
                let ratio = normal / knee;
                (
                    normal / (1.0 + ratio).sqrt(),
                    normal_g * (1.0 + 0.5 * ratio) / (1.0 + ratio).powf(1.5),
                )
            } else {
                (normal, normal_g)
            };
            for route in 0..3 {
                let (instance, global) = match route {
                    0 => (format!("TEMP={temperature}"), String::new()),
                    1 => (format!("DTEMP={}", temperature - 27.0), String::new()),
                    _ => (String::new(), format!(".temp {temperature}")),
                };
                let deck = Netlist::parse_with_options(
                    &format!("Xyce diode temperature knee\nV1 n 0 DC {voltage:.17e} AC 1\nD1 n 0 dm {instance}\n.model dm D(IS=1e-14 N=1 EG=1.11 XTI=3 IKF=1m TIKF={coefficient} CJO=0 TT=2n TNOM={nominal})\n{global}\n.options GMIN={gmin} RELTOL=1e-8 ABSTOL=1e-15 VNTOL=1e-12\n.end\n"),
                    rspice_core::netlist::NetlistParseOptions {
                        expression_dialect: rspice_core::config::ExpressionDialect::Xyce,
                        ..Default::default()
                    },
                ).unwrap();
                assert!(deck.diagnostics.is_empty());
                let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
                config.convergence_config.gmin_target = 0.0;
                let engine = Engine::new(config);
                let point = engine.run_dc_op(&deck).unwrap();
                for current in [
                    -branch_current(&point, "V1"),
                    point.try_dc_observable_named("I(D1)").unwrap(),
                ] {
                    assert!(
                        (current - expected_i).abs() < 1e-14 + 1e-9 * expected_i.abs(),
                        "route={route} TEMP={temperature} TNOM={nominal} TIKF={coefficient} GMIN={gmin}: {current:e} vs {expected_i:e}"
                    );
                }
                let ac = engine.run_ac(&deck, &[1e7]).unwrap();
                let index = ac[0]
                    .branch_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case("v1"))
                    .unwrap();
                let actual = -ac[0].currents[index];
                let expected_b = std::f64::consts::TAU * 1e7 * 2e-9 * expected_g;
                assert!((actual.re - expected_g).abs() < 1e-13 + 1e-9 * expected_g.abs());
                assert!((actual.im - expected_b).abs() < 1e-13 + 1e-9 * expected_b.abs());
            }
        }
    }
}

#[test]
fn diode_xyce_scaling_preserves_injection_and_series_admittance() {
    let vt: f64 = 300.15 * 1.380_622_6e-23 / 1.602_191_8e-19;
    let v: f64 = 0.65;
    for area in [4.0, 0.25, 1.0] {
        for mult in [1.0, 3.0, 0.5] {
            for gmin in [0.0, 1e-3] {
                for resistance in [0.0, 10.0] {
                    // Xyce applies AREA to IS/CJO/RS, leaves IKF unchanged,
                    // then multiplies the completed F/Q (including GMIN) by M.
                    let normal = area * 1e-14 * (v / vt).exp_m1() + gmin * v;
                    let normal_g = area * 1e-14 * (v / vt).exp() / vt + gmin;
                    let r = normal / 1e-3;
                    let expected_i = mult * normal / (1.0 + r).sqrt();
                    let expected_g = mult * normal_g * (1.0 + 0.5 * r) / (1.0 + r).powf(1.5);
                    let series = resistance / (area * mult);
                    let supply = v + series * expected_i;
                    let deck = Netlist::parse(&format!("Xyce diode scaling\nV1 a 0 DC {supply:.17e} AC 1\nD1 a 0 dm AREA={area} M={mult}\n.model dm D(IS=1e-14 N=1 IKF=1m RS={resistance} CJO=1p VJ=1 M=0 TT=2n)\n.options GMIN={gmin} RELTOL=1e-9 ABSTOL=1e-15 VNTOL=1e-12\n.end\n")).unwrap();
                    let mut config =
                        SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
                    config.convergence_config.gmin_target = 0.0;
                    let engine = Engine::new(config);
                    let point = engine.run_dc_op(&deck).unwrap();
                    for actual in [
                        -branch_current(&point, "V1"),
                        point.try_dc_observable_named("I(D1)").unwrap(),
                    ] {
                        assert!(
                            (actual - expected_i).abs() < 1e-14 + 1e-8 * expected_i.abs(),
                            "AREA={area} M={mult} GMIN={gmin} RS={resistance}: {actual:e} vs {expected_i:e}"
                        );
                    }
                    let ac = engine.run_ac(&deck, &[1e7]).unwrap();
                    let index = ac[0]
                        .branch_names
                        .iter()
                        .position(|n| n.eq_ignore_ascii_case("v1"))
                        .unwrap();
                    let junction = rspice_core::Complex64::new(
                        expected_g,
                        std::f64::consts::TAU * 1e7 * (area * mult * 1e-12 + 2e-9 * expected_g),
                    );
                    let expected = junction / (1.0 + series * junction);
                    let actual = -ac[0].currents[index];
                    assert!(
                        (actual - expected).norm() < 1e-13 + 1e-8 * expected.norm(),
                        "AC AREA={area} M={mult} GMIN={gmin} RS={resistance}: {actual:?} vs {expected:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn diode_xyce_scaling_preserves_breakdown_voltage_and_gmin() {
    let vt: f64 = 300.15 * 1.380_622_6e-23 / 1.602_191_8e-19;
    // Xyce's IBV matching operates on model densities, independently of AREA.
    let xbv = xyce_matched_breakdown_voltage(1e-14, 1e-3, 5.0, 1.0, vt);
    for area in [4.0, 0.25, 1.0] {
        for mult in [1.0, 3.0, 0.5] {
            for gmin in [0.0, 1e-3] {
                let avalanche = area * 1e-14 * ((5.0 - xbv) / vt).exp();
                let expected_i = mult * (-avalanche - 5.0 * gmin);
                let expected_g = mult * (avalanche / vt + gmin);
                let deck = Netlist::parse(&format!("Xyce breakdown scaling\nV1 a 0 DC -5 AC 1\nD1 a 0 dm AREA={area} M={mult}\n.model dm D(IS=1e-14 N=1 BV=5 IBV=1m CJO=0 TT=2n)\n.options GMIN={gmin} RELTOL=1e-9 ABSTOL=1e-15 VNTOL=1e-12\n.end\n")).unwrap();
                let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
                config.convergence_config.gmin_target = 0.0;
                let engine = Engine::new(config);
                let point = engine.run_dc_op(&deck).unwrap();
                for actual in [
                    -branch_current(&point, "V1"),
                    point.try_dc_observable_named("I(D1)").unwrap(),
                ] {
                    assert!(
                        (actual - expected_i).abs() < 1e-14 + 1e-8 * expected_i.abs(),
                        "BV AREA={area} M={mult} GMIN={gmin}: {actual:e} vs {expected_i:e}"
                    );
                }
                let ac = engine.run_ac(&deck, &[1e7]).unwrap();
                let index = ac[0]
                    .branch_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case("v1"))
                    .unwrap();
                let expected = rspice_core::Complex64::new(
                    expected_g,
                    std::f64::consts::TAU * 1e7 * 2e-9 * expected_g,
                );
                let actual = -ac[0].currents[index];
                assert!((actual - expected).norm() < 1e-13 + 1e-8 * expected.norm());
            }
        }
    }
}

#[test]
fn diode_ngspice_scaling_keeps_gmin_outside_parameter_multiplicity() {
    let vt: f64 = 300.15 * 1.380_648_52e-23 / 1.602_176_620_8e-19;
    let normal = 3.0 * 1e-14 * (0.65 / vt).exp_m1();
    let expected = normal / (1.0 + (normal / 3e-3).sqrt()) + 1e-3 * 0.65;
    let deck = Netlist::parse("ngspice diode multiplicity\nV1 a 0 .65\nD1 a 0 dm M=3\n.model dm D(IS=1e-14 N=1 IKF=1m CJO=0)\n.options GMIN=1m\n.end\n").unwrap();
    let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice);
    config.convergence_config.gmin_target = 0.0;
    let point = Engine::new(config).run_dc_op(&deck).unwrap();
    let actual = -branch_current(&point, "V1");
    assert!((actual - expected).abs() < 1e-14 + 1e-9 * expected.abs());
}

#[test]
fn diode_xyce_scaling_gmin_matches_parallel_instances() {
    let vt: f64 = 300.15 * 1.380_622_6e-23 / 1.602_191_8e-19;
    let expected = 3.0 * (1e-14 * (0.1 / vt).exp_m1() + 1e-3 * 0.1);
    let deck = Netlist::parse("Xyce diode GMIN multiplicity\nV1 a 0 .1\nD1 a 0 dm M=3\n.model dm D(IS=1e-14 N=1 CJO=0)\n.options GMIN=1m\n.end\n").unwrap();
    let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
    config.convergence_config.gmin_target = 0.0;
    let point = Engine::new(config).run_dc_op(&deck).unwrap();
    let actual = -branch_current(&point, "V1");
    assert!(
        (actual - expected).abs() < 1e-14 + 1e-9 * expected.abs(),
        "GMIN M=3: {actual:e} vs {expected:e}"
    );
}

// Xyce 7.10 N_DEV_Diode.C updateTemperature: model-level IBV matching.
fn xyce_matched_breakdown_voltage(isat: f64, ibv: f64, bv: f64, nbv: f64, vt: f64) -> f64 {
    if ibv < isat * bv / vt {
        return bv;
    }
    let mut xbv = bv - nbv * vt * (1.0 + ibv / isat).ln();
    for _ in 0..25 {
        xbv = bv - nbv * vt * (ibv / isat + 1.0 - xbv / vt).ln();
        let matched = isat * (((bv - xbv) / (nbv * vt)).exp_m1() + xbv / vt);
        if (matched - ibv).abs() <= 1e-3 * ibv {
            break;
        }
    }
    xbv
}

#[test]
fn diode_xyce_model_default_nbv_follows_processed_emission_coefficient() {
    // N_DEV_Diode.C Model::processParams overrides the registry's NBV=1
    // default with N; an explicitly authored NBV remains authoritative.
    for n in [0.8, 1.0, 2.0] {
        for authored in [None, Some(n), Some(1.3)] {
            let nbv = authored.unwrap_or(n);
            let parameter = authored.map_or(String::new(), |v| format!("NBV={v}"));
            for temperature in [-23.0, 27.0, 127.0] {
                let temp: f64 = temperature + 273.15;
                let vt = temp * 1.380_622_6e-23 / 1.602_191_8e-19;
                let ratio = temp / 300.15;
                let isat = 1e-14 * ((ratio - 1.0) * 1.11 / (n * vt) + 3.0 / n * ratio.ln()).exp();
                let xbv = xyce_matched_breakdown_voltage(isat, 1e-3, 5.0, nbv, vt);
                let expected_i = -isat * ((5.02 - xbv) / (nbv * vt)).exp();
                let expected_g = -expected_i / (nbv * vt);
                let deck = Netlist::parse(&format!("Xyce processed NBV default\nV1 a 0 DC -5.02 AC 1\nD1 a 0 dm TEMP={temperature}\n.model dm D(IS=1e-14 N={n} {parameter} BV=5 IBV=1m EG=1.11 XTI=3 TNOM=27 CJO=0 TT=2n)\n.options GMIN=0\n.end\n")).unwrap();
                let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
                config.convergence_config.gmin_target = 0.0;
                let engine = Engine::new(config);
                let point = engine.run_dc_op(&deck).unwrap();
                for actual in [
                    -branch_current(&point, "V1"),
                    point.try_dc_observable_named("I(D1)").unwrap(),
                ] {
                    assert!(
                        (actual - expected_i).abs() < 1e-14 + 1e-8 * expected_i.abs(),
                        "N={n} NBV={authored:?} TEMP={temperature}: {actual:e} vs {expected_i:e}"
                    );
                }
                let ac = engine.run_ac(&deck, &[1e6]).unwrap();
                let index = ac[0]
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("v1"))
                    .unwrap();
                let expected = rspice_core::Complex64::new(
                    expected_g,
                    std::f64::consts::TAU * 1e6 * 2e-9 * expected_g,
                );
                assert!(
                    (-ac[0].currents[index] - expected).norm() < 1e-13 + 1e-8 * expected.norm(),
                    "AC N={n} NBV={authored:?} TEMP={temperature}"
                );
            }
        }
    }
}

#[test]
fn diode_xyce_model_activation_energy_uses_the_reference_lower_bound() {
    for dialect in [SpiceDialect::Xyce, SpiceDialect::Ngspice] {
        for energy in [-0.2_f64, 0.02, 0.1, 1.11] {
            for temperature in [-23.0, 27.0, 127.0] {
                let temp: f64 = temperature + 273.15;
                let k_over_q = if dialect == SpiceDialect::Xyce {
                    1.380_622_6e-23 / 1.602_191_8e-19
                } else {
                    1.380_648_52e-23 / 1.602_176_620_8e-19
                };
                let vt = temp * k_over_q;
                let ratio = temp / 300.15;
                let resolved = if dialect == SpiceDialect::Xyce {
                    energy.max(0.1)
                } else {
                    energy
                };
                // Each density uses its own emission coefficient. M=0 leaves
                // the recombination generation factor equal to one.
                let (mut expected_i, mut expected_g) = (0.0, 0.0);
                for (density, emission) in [(1e-14, 1.0), (1e-12, 2.0), (2e-15, 1.5)] {
                    let isat = density
                        * ((ratio - 1.0) * resolved / (emission * vt)
                            + 3.0 / emission * ratio.ln())
                        .exp();
                    expected_i += isat * (0.5 / (emission * vt)).exp_m1();
                    expected_g += isat * (0.5 / (emission * vt)).exp() / (emission * vt);
                }
                let deck = Netlist::parse(&format!("Processed diode EG\nV1 a 0 DC .5 AC 1\nD1 a 0 dm TEMP={temperature} PJ=1\n.model dm D(IS=1e-14 N=1 ISR=1e-12 NR=2 JSW=2e-15 NS=1.5 M=0 EG={energy} XTI=3 TNOM=27 CJO=0 CJSW=0 TT=2n)\n.options GMIN=0\n.end\n")).unwrap();
                let mut config = SimulationConfig::default().with_spice_dialect(dialect);
                config.convergence_config.gmin_target = 0.0;
                let engine = Engine::new(config);
                let point = engine.run_dc_op(&deck).unwrap();
                for actual in [
                    -branch_current(&point, "V1"),
                    point.try_dc_observable_named("I(D1)").unwrap(),
                ] {
                    assert!(
                        (actual - expected_i).abs() < 1e-15 + 1e-8 * expected_i.abs(),
                        "{dialect:?} EG={energy} TEMP={temperature}: {actual:e} vs {expected_i:e}"
                    );
                }
                let ac = engine.run_ac(&deck, &[1e6]).unwrap();
                let index = ac[0]
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("v1"))
                    .unwrap();
                let expected = rspice_core::Complex64::new(
                    expected_g,
                    std::f64::consts::TAU * 1e6 * 2e-9 * expected_g,
                );
                assert!(
                    (-ac[0].currents[index] - expected).norm() < 1e-14 + 1e-8 * expected.norm(),
                    "AC {dialect:?} EG={energy} TEMP={temperature}"
                );
            }
        }
    }
}

// Xyce updateTemperature's junction mapping, evaluated independently of the
// core model. LEVEL=2 uses the PSpice bottom-junction law; sidewalls use LEVEL=1.
fn reference_diode_junction(
    temp: f64,
    k_over_q: f64,
    cj: f64,
    vj: f64,
    m: f64,
    level: u8,
) -> (f64, f64) {
    let bandgap = |t: f64| 1.16 - 7.02e-4 * t * t / (t + 1108.0);
    let ratio = temp / 300.15;
    let vt = k_over_q * temp;
    if level == 2 {
        let potential = (vj - bandgap(300.15)) * ratio - 3.0 * vt * ratio.ln() + bandgap(temp);
        let capacitance = cj / (1.0 + m * (4e-4 * (temp - 300.15) + 1.0 - potential / vj));
        return (capacitance, potential);
    }
    let shift =
        |t: f64| bandgap(t) - 1.1150877 * (t / 300.15) - 3.0 * k_over_q * t * (t / 300.15).ln();
    let pbo = vj - shift(300.15);
    let potential = shift(temp) + ratio * pbo;
    let capacitance = cj / (1.0 - m * (vj - pbo) / pbo)
        * (1.0 + m * (4e-4 * (temp - 300.15) - (potential - pbo) / pbo));
    (capacitance, potential)
}

#[test]
fn diode_xyce_model_grading_uses_the_reference_upper_bound() {
    for (dialect, level) in [
        (SpiceDialect::Xyce, 1),
        (SpiceDialect::Xyce, 2),
        (SpiceDialect::Ngspice, 1),
    ] {
        let k_over_q = if dialect == SpiceDialect::Xyce {
            1.380_622_6e-23 / 1.602_191_8e-19
        } else {
            1.380_648_52e-23 / 1.602_176_620_8e-19
        };
        for temperature in [27.0, 127.0] {
            let temp: f64 = temperature + 273.15;
            let vt = k_over_q * temp;
            let ratio = temp / 300.15;
            let saturation = |density: f64, emission: f64| {
                density
                    * ((ratio - 1.0) * 1.11 / (emission * vt) + 3.0 / emission * ratio.ln()).exp()
            };
            for authored in [0.5_f64, 0.9, 1.2] {
                let m = if dialect == SpiceDialect::Xyce {
                    authored.min(0.9)
                } else {
                    authored
                };
                let (cj, phi) = reference_diode_junction(temp, k_over_q, 1e-9, 1.0, m, level);
                // The Xyce clamp applies only to bottom M, not MJSW.
                let (sw_cj, sw_phi) = reference_diode_junction(temp, k_over_q, 2e-10, 1.0, 1.2, 1);
                for fc in [0.5_f64, 1.2] {
                    for voltage in [-1.0, 0.3, 0.8] {
                        let capacitance = |zero: f64, potential: f64, grading: f64, cutoff: f64| {
                            if voltage < cutoff * potential {
                                zero * (1.0 - voltage / potential).powf(-grading)
                            } else {
                                zero * (1.0 - cutoff).powf(-1.0 - grading)
                                    * (1.0 - cutoff * (1.0 + grading)
                                        + grading * voltage / potential)
                            }
                        };
                        let expected_c = capacitance(cj, phi, m, fc.min(0.95))
                            + capacitance(sw_cj, sw_phi, 1.2, 0.5);
                        let isat = saturation(1e-16, 1.0);
                        let boundary = -3.0 * vt;
                        let (mut expected_i, mut expected_g) = if voltage >= boundary {
                            (
                                isat * (voltage / vt).exp_m1(),
                                isat * (voltage / vt).exp() / vt,
                            )
                        } else {
                            let a = (3.0 * vt / (voltage * std::f64::consts::E)).powi(3);
                            (-isat * (1.0 + a), 3.0 * isat * a / voltage)
                        };
                        if voltage >= boundary || dialect == SpiceDialect::Ngspice {
                            let evaluation = voltage.max(boundary);
                            let isr = saturation(1e-12, 2.0);
                            let base_i = isr * (evaluation / (2.0 * vt)).exp_m1();
                            let base_g = isr * (evaluation / (2.0 * vt)).exp() / (2.0 * vt);
                            let normalized = 1.0 - evaluation / phi;
                            let base = normalized * normalized + 0.005;
                            let factor = base.powf(0.5 * m);
                            expected_i += base_i * factor;
                            if voltage >= boundary {
                                expected_g += base_g * factor
                                    - base_i * m * normalized / phi * base.powf(0.5 * m - 1.0);
                            }
                        }
                        let deck=Netlist::parse(&format!("Processed diode grading\nV1 a 0 DC {voltage} AC 1\nD1 a 0 dm TEMP={temperature} PJ=1\n.model dm D(LEVEL={level} IS=1e-16 N=1 ISR=1e-12 NR=2 CJO=1n VJ=1 M={authored} FC={fc} CJSW=.2n VJSW=1 MJSW=1.2 FCS=.5 EG=1.11 XTI=3 TNOM=27 TT=0)\n.options GMIN=0\n.end\n")).unwrap();
                        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
                        config.convergence_config.gmin_target = 0.0;
                        let engine = Engine::new(config);
                        let point = engine.run_dc_op(&deck).unwrap();
                        for actual in [
                            -branch_current(&point, "v1"),
                            point.try_dc_observable_named("I(D1)").unwrap(),
                        ] {
                            assert!(
                                (actual - expected_i).abs() < 1e-15 + 1e-8 * expected_i.abs(),
                                "{dialect:?} LEVEL={level} TEMP={temperature} M={authored} FC={fc} V={voltage}: {actual:e} vs {expected_i:e}"
                            );
                        }
                        let ac = engine.run_ac(&deck, &[1e6]).unwrap();
                        let index = ac[0]
                            .branch_names
                            .iter()
                            .position(|n| n.eq_ignore_ascii_case("v1"))
                            .unwrap();
                        let actual = -ac[0].currents[index];
                        let expected = rspice_core::Complex64::new(
                            expected_g,
                            std::f64::consts::TAU * 1e6 * expected_c,
                        );
                        assert!(
                            (actual.re - expected.re).abs() < 1e-14 + 1e-8 * expected.re.abs(),
                            "AC tangent {dialect:?} LEVEL={level} TEMP={temperature} M={authored} FC={fc} V={voltage}: {actual:?} vs {expected:?}"
                        );
                        assert!(
                            (actual.im - expected.im).abs() < 1e-14 + 1e-8 * expected.im.abs(),
                            "AC charge {dialect:?} LEVEL={level} TEMP={temperature} M={authored} FC={fc} V={voltage}: {actual:?} vs {expected:?}"
                        );
                    }
                }
            }
        }
    }
}

fn assert_diode_hb_depletion_oracle(
    dialect: SpiceDialect,
    authored_m: f64,
    authored_fc: f64,
    bias: f64,
) {
    use rspice_core::Complex64;
    use rspice_core::analysis::harmonic_balance::HbConfig;
    let m = if dialect == SpiceDialect::Xyce {
        authored_m.min(0.9)
    } else {
        authored_m
    };
    let fc = authored_fc.min(0.95);
    let amplitude = 0.005;
    let frequency = 1e6;
    let omega = std::f64::consts::TAU * frequency;
    let vt = 300.15
        * if dialect == SpiceDialect::Xyce {
            1.380_622_6e-23 / 1.602_191_8e-19
        } else {
            1.380_648_52e-23 / 1.602_176_620_8e-19
        };
    let deck = Netlist::parse(&format!("Resolved diode HB charge\nV1 a 0 SIN({bias} {amplitude} {frequency})\nD1 a 0 dm\n.model dm D(IS=1e-30 N=1 CJO=1n VJ=1 M={authored_m} FC={authored_fc} TT=0)\n.options GMIN=0\n.end\n")).unwrap();
    let mut config = SimulationConfig::default().with_spice_dialect(dialect);
    config.convergence_config.gmin_target = 0.0;
    let mut hb = HbConfig::new(frequency)
        .with_harmonics(7)
        .with_tolerance(1e-10);
    hb.abstol = 1e-15;
    let result = Engine::new(config).run_hb(&deck, hb).unwrap();
    let source = &result
        .result
        .mna_branch_currents
        .iter()
        .find(|row| row.device_name.eq_ignore_ascii_case("v1"))
        .unwrap()
        .coefficients;
    let diode = &result
        .device_currents
        .iter()
        .find(|row| row.probe.eq_ignore_ascii_case("I(D1)"))
        .unwrap()
        .coefficients;
    // Independent quadrature of I(V) + C(V)*dV/dt, using 8192 points instead
    // of the solver's FFT grid. Compare both delivered diode and MNA currents.
    for h in 0..=3 {
        let mut expected = Complex64::ZERO;
        for sample in 0..8192 {
            let phase = std::f64::consts::TAU * sample as f64 / 8192.0;
            let voltage = bias + amplitude * phase.sin();
            let capacitance = if voltage < fc {
                1e-9 * (1.0 - voltage).powf(-m)
            } else {
                1e-9 * (1.0 - fc).powf(-1.0 - m) * (1.0 - fc * (1.0 + m) + m * voltage)
            };
            let conduction = if voltage >= -3.0 * vt {
                1e-30 * (voltage / vt).exp_m1()
            } else {
                -1e-30 * (1.0 + (3.0 * vt / (voltage * std::f64::consts::E)).powi(3))
            };
            let current = conduction + capacitance * amplitude * omega * phase.cos();
            expected += Complex64::from_polar(current, -(h as f64) * phase);
        }
        expected *= if h == 0 { 1.0 / 8192.0 } else { 2.0 / 8192.0 };
        for (name, actual) in [("I(D1)", diode[h]), ("-I(V1)", -source[h])] {
            assert!(
                (actual - expected).norm() < 1e-14 + 1e-8 * expected.norm(),
                "{dialect:?} M={authored_m} FC={authored_fc} V={bias} h={h} {name}: {actual:?} vs {expected:?}"
            );
        }
    }
}

#[test]
fn diode_hb_projects_xyce_processed_grading() {
    for m in [0.95, 1.2] {
        assert_diode_hb_depletion_oracle(SpiceDialect::Xyce, m, 0.5, -1.0);
    }
}

#[test]
fn diode_hb_projects_native_cutoff_above_point_ninety_five() {
    for dialect in [SpiceDialect::Xyce, SpiceDialect::Ngspice] {
        assert_diode_hb_depletion_oracle(dialect, 0.5, 0.97, 0.96);
    }
}

#[test]
fn diode_hb_admits_finite_cutoff_normalized_by_the_native_model() {
    for dialect in [SpiceDialect::Xyce, SpiceDialect::Ngspice] {
        assert_diode_hb_depletion_oracle(dialect, 0.5, 1.2, 0.96);
    }
}

#[test]
fn split_sidewall_noise_reports_the_authored_diode() {
    // An RSW sidewall is built as a twin diode with its own RS and RSW
    // resistors, but ngspice's dionoise.c reports all of them as D2's own
    // sources (`_rs`, `_rsw`, `_id`, `_idsw`): no builder name may surface.
    let deck = Netlist::parse(
        "RSW noise names\nV2 a2 0 dc 0.8 ac 1\nR1 a2 b2 1k\nD2 b2 0 M2 PJ=10\n\
         .model M2 D(IS=1e-14 JSW=1e-14 NS=1.2 RS=10 RSW=100)\n.end\n",
    )
    .unwrap();
    let point = Engine::new(SimulationConfig::default())
        .run_noise_named_with_input_source_and_abort(
            &deck,
            "b2",
            None,
            "V2",
            &[1e3],
            300.15,
            &NoAbort,
        )
        .expect("noise through a split sidewall")
        .pop()
        .unwrap();
    let mut diode_sources = Vec::new();
    for contribution in &point.contributions {
        let identity = &contribution.identity;
        assert!(
            !identity.device.contains("__") && !identity.device.contains('.'),
            "a builder twin surfaced as a noise source: {identity:?}"
        );
        if identity.device.eq_ignore_ascii_case("D2") {
            diode_sources.push(identity.mechanism.clone().unwrap_or_default());
        }
    }
    for mechanism in ["RS", "RSW", "ID", "IDSW"] {
        assert!(
            diode_sources.iter().any(|m| m == mechanism),
            "D2 lacks its {mechanism} source: {diode_sources:?}"
        );
    }
}

/// QSPICE and LTspice 26.1.1 batch: V(b) of a resistor-fed idealized clamp.
#[test]
fn an_idealized_card_clamps_at_its_forward_and_reverse_knees() {
    for (drive, clamped) in [
        (-8.0, -3.098033),
        (-4.0, -3.019602),
        (4.0, 0.7326726),
        (8.0, 0.7722765),
    ] {
        let deck = format!(
            "idealized clamp\nV1 a 0 {drive}\nR1 a b 100\nD1 b 0 DI\n\
             .model DI D(Ron=1 Roff=1Meg Vfwd=.7 Vrev=3 Rrev=2)\n.op\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("idealized deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .expect("idealized clamp converges");
        let voltage = result.try_voltage_named("b").unwrap();
        assert_close("clamped node", voltage, clamped, 1e-6, 1e-9);
    }
}

/// Xyce's `DEVICE VOLTLIM=0` drops the diode's initJct tVcrit seed and
/// pnjlim (N_DEV_Diode.C:1149-1176, 1198). That changes the Newton path and
/// nothing else: a diode driven forward, and reverse into breakdown, solves
/// to the operating point the limited solve reaches.
#[test]
fn a_diode_solves_with_voltage_limiting_disabled() {
    for model in ["is=1e-14", "is=1e-14 bv=5 ibv=1e-3"] {
        for source in ["V1 in 0 10", "V1 0 in 10"] {
            let deck = format!(
                "diode with and without voltage limiting\n{source}\nR1 in a 1k\nD1 a 0 dmod\n\
                 .model dmod D({model})\n.op\n.end\n"
            );
            let netlist = Netlist::parse(&deck).expect("diode deck parses");
            let output = |device_voltage_limiting: bool| {
                Engine::new(SimulationConfig {
                    device_voltage_limiting,
                    ..SimulationConfig::default()
                })
                .run_dc_op(&netlist)
                .unwrap_or_else(|err| {
                    panic!("{model} {source} with VOLTLIM={device_voltage_limiting}: {err}")
                })
                .try_voltage_named("a")
                .expect("V(a)")
            };
            let (limited, unlimited) = (output(true), output(false));
            assert!(
                (limited - unlimited).abs() <= 1.0e-6,
                "{model} {source}: V(a) {limited} limited, {unlimited} unlimited"
            );
        }
    }
}
