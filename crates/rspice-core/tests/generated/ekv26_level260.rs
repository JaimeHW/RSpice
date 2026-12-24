//! A MOS LEVEL=260 card runs on the generated EKV 2.6 module (`ekv_va`), and
//! keeps the DC, AC, transient and noise answers it was pinned to: Xyce 7.10's
//! EKV26 regression decks and the EKV 2.6 Verilog-A equations evaluated by
//! hand.

use num_complex::Complex64;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;
use rspice_core::solver::SimulationResult;
use std::sync::Arc;

const EKV26_NMOS_MODEL: &str = r#".MODEL N NMOS (
+ LEVEL  = 260
+ TNOM = 27.00
+ COX = 4.379E-3
+ XJ = 22.53n
+ VTO = 570.6E-3
+ TCV = 1.194E-3
+ GAMMA = 670.7E-3
+ PHI = 450.0E-3
+ KP = 232.1E-6
+ BEX =-1.828
+ THETA=0.0
+ E0 = 42.216MEG
+ UCRIT = 3.146E6
+ UCEX=0.8
+ LAMBDA = 228.3E-3
+ DL =-60.86n
+ DW =-209.7n
+ WETA = 2.001
+ LETA = 264.6E-3
+ Q0 = 230e-6
+ LK=0.4e-6
+ IBA = 0.000
+ IBB = 300.0E6
+ IBBT = 800.0E-6
+ IBN = 1.000
+ RSH = 0.000
+ HDIF = 0.000
+ AVTO = 0.000
+ AKP = 1e-6
+ )"#;

const EKV26_PMOS_MODEL: &str = r#".MODEL P PMOS (
+ LEVEL  = 260
+ TNOM = 27.00
+ COX = 4.379E-3
+ XJ = 22.53n
+ VTO =-570.6e-3
+ TCV =-1.194e-3
+ GAMMA = 670.7e-3
+ PHI = 450.0E-3
+ KP = 232.1e-6
+ BEX =-1.828
+ THETA=0
+ E0 = 42.216MEG
+ UCRIT = 3.146E6
+ UCEX=0.8
+ LAMBDA = 228.3e-3
+ DL =-60.86n
+ DW =-209.7n
+ WETA=2.001
+ LETA=264.6e-3
+ Q0 = 230e-6
+ LK=0.4e-6
+ IBA = 0.000
+ IBB = 300.0E6
+ IBBT = 800.0E-6
+ IBN = 1.000
+ RSH = 0.000
+ HDIF = 0.000
+ AVTO = 0.000
+ AKP = 1e-6
+ )"#;

fn ekv26_nmos_op_deck(vg: f64, vd: f64) -> String {
    format!(
        "* Xyce Regression EKV26/test_ekv26_nmos.cir selected operating point\n\
         .options temp=27 gmin=0\n\
         {EKV26_NMOS_MODEL}\n\
         v1 g 0 dc {vg:.15e}\n\
         v2 d1 0 dc {vd:.15e}\n\
         vdmon d1 d 0\n\
         mfoo d g 0 0 n l=.35u w=.8u as=1e-12 ad=1e-12 ps=2e-6 pd=2e-6\n\
         .op\n\
         .end\n"
    )
}

fn ekv26_pmos_op_deck(vg: f64, vd: f64) -> String {
    format!(
        "* Xyce Regression EKV26/test_ekv26_pmos.cir selected operating point\n\
         .options temp=27 gmin=0\n\
         {EKV26_PMOS_MODEL}\n\
         v1 g 0 dc {vg:.15e}\n\
         v2 d1 0 dc {vd:.15e}\n\
         vdmon d1 d 0\n\
         mfoo d g 0 0 p l=.45u w=.8u as=1e-12 ad=1e-12 ps=2e-6 pd=2e-6\n\
         .op\n\
         .end\n"
    )
}

fn branch_current(result: &SimulationResult, branch: &str) -> f64 {
    result
        .branch_current_named(branch)
        .unwrap_or_else(|| panic!("missing branch {branch} in {:?}", result.branch_names))
}

fn ac_branch_current(result: &rspice_core::analysis::ac::AcResult, branch: &str) -> Complex64 {
    let index = result
        .branch_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(branch))
        .unwrap_or_else(|| panic!("missing AC branch {branch} in {:?}", result.branch_names));
    result.currents[index]
}

fn assert_abs_or_rel_close(label: &str, got: f64, expected: f64, rel_tol: f64, abs_tol: f64) {
    let abs = (got - expected).abs();
    let tol = abs_tol.max(rel_tol * expected.abs());
    assert!(
        abs <= tol,
        "{label}: got {got:.12e}, expected {expected:.12e}, abs {abs:.3e} > {tol:.3e}"
    );
}

fn assert_complex_abs_or_rel_close(
    label: &str,
    got: Complex64,
    expected: Complex64,
    rel_tol: f64,
    abs_tol: f64,
) {
    let abs = (got - expected).norm();
    let tol = abs_tol.max(rel_tol * expected.norm());
    assert!(
        abs <= tol,
        "{label}: got ({:.12e},{:.12e}), expected ({:.12e},{:.12e}), abs {:.3e} > {:.3e}",
        got.re,
        got.im,
        expected.re,
        expected.im,
        abs,
        tol
    );
}

fn interpolate(time: &[f64], values: &[f64], target: f64) -> f64 {
    assert_eq!(time.len(), values.len(), "time and value vectors align");
    if target <= time[0] {
        return values[0];
    }
    for index in 1..time.len() {
        if time[index] >= target {
            let t0 = time[index - 1];
            let t1 = time[index];
            let y0 = values[index - 1];
            let y1 = values[index];
            if (t1 - t0).abs() <= f64::EPSILON {
                return y1;
            }
            let alpha = (target - t0) / (t1 - t0);
            return y0 + alpha * (y1 - y0);
        }
    }
    *values.last().expect("nonempty waveform")
}

#[test]
fn ekv26_level260_ac_junction_depletion_currents_match_xyce26_oracle() {
    let deck = "* Xyce EKV 2.6 Verilog-A junction depletion AC oracle\n\
         .options temp=27 gmin=0\n\
         .model N NMOS (LEVEL=260 TNOM=27 VTO=0.5 TCV=0 GAMMA=0 PHI=0.5 KP=1e-30 \
         COX=1e-18 XJ=1n DL=0 DW=0 WETA=0 LETA=0 Q0=0 LAMBDA=0 IBA=0 \
         RSH=0 HDIF=0 XD_JS=0 XD_JSW=0 XD_JSWG=0 XD_GMIN=0 \
         XD_CJ=2e-3 XD_CJSW=3e-10 XD_CJSWG=4e-10 \
         XD_MJ=0.45 XD_MJSW=0.35 XD_MJSWG=0.25 \
         XD_PB=0.8 XD_PBSW=0.6 XD_PBSWG=0.55)\n\
         M1 D G S B n W=5u L=1u AD=2e-12 PD=3e-6 AS=0 PS=0\n\
         Vd D 0 DC 0.25 AC 1\n\
         Vg G 0 DC 0 AC 0\n\
         Vs S 0 DC 0 AC 0\n\
         Vb B 0 DC 0 AC 0\n\
         .end\n";
    let netlist = Netlist::parse(deck).expect("EKV26 junction AC charge deck parses");
    let freqs = [1.0e8];
    let results = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &freqs)
        .expect("EKV26 junction AC charge solve runs");

    // Xyce 7.10 EKV 2.6 uses qjd=(csb_d+cssw_d+csswg_d)*Vdb,
    // I(d,b)<+ddt(qjd)*TYPE*M.  At Vdb=0.25 V the generated Xyce
    // derivative is dqjd/dVdb=5.553649682205238e-15 C/V, so the
    // voltage-source current convention gives -j*2*pi*f*dqjd/dVdb.
    let result = &results[0];
    assert_abs_or_rel_close(
        "Xyce EKV26 junction AC frequency",
        result.frequency,
        1.0e8,
        1.0e-12,
        1.0e-6,
    );
    assert_complex_abs_or_rel_close(
        "Xyce EKV26 junction AC I(VD)",
        ac_branch_current(result, "vd"),
        Complex64::new(0.0, -3.489_461_008_445_452e-6),
        2.0e-4,
        1.0e-11,
    );
    assert_complex_abs_or_rel_close(
        "Xyce EKV26 junction AC I(VB)",
        ac_branch_current(result, "vb"),
        Complex64::new(0.0, 3.489_461_008_445_452e-6),
        2.0e-4,
        1.0e-11,
    );
    assert_complex_abs_or_rel_close(
        "Xyce EKV26 junction AC I(VG)",
        ac_branch_current(result, "vg"),
        Complex64::new(0.0, 0.0),
        2.0e-4,
        1.0e-11,
    );
    assert_complex_abs_or_rel_close(
        "Xyce EKV26 junction AC I(VS)",
        ac_branch_current(result, "vs"),
        Complex64::new(0.0, 0.0),
        2.0e-4,
        1.0e-11,
    );
}

#[test]
fn ekv26_level260_ac_intrinsic_charge_currents_match_xyce26_charge_oracle() {
    let deck = format!(
        "* Xyce EKV 2.6 Verilog-A intrinsic AC terminal-charge oracle\n\
         .options temp=27 gmin=0\n\
         {EKV26_NMOS_MODEL}\n\
         M1 D G S B n W=10u L=1u AS=0 AD=0 PS=0 PD=0\n\
         Vd D 0 DC 1 AC 0\n\
         Vg G 0 DC 0.8 AC 1\n\
         Vs S 0 DC 0 AC 0\n\
         Vb B 0 DC -1 AC 0\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("EKV26 AC charge deck parses");
    let freqs = [1.0e6, 1.0e8, 1.0e9];
    let results = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &freqs)
        .expect("EKV26 AC charge solve runs");

    // Hard numeric points from the Xyce 7.10 EKV 2.6 Verilog-A current
    // equations plus the intrinsic terminal-charge Jacobian at
    // V(D,G,S,B)=(1,0.8,0,-1). Voltage-source current convention is the
    // negative of the EKV terminal-current row response.
    let oracle = [
        (
            1.0e6,
            Complex64::new(-1.860_118_827_445e-4, 5.388_843_440_055e-8),
            Complex64::new(0.0, -1.587_664_565_478e-7),
            Complex64::new(1.860_118_827_445e-4, 8.386_413_194_165e-8),
            Complex64::new(0.0, 2.101_389_019_257e-8),
        ),
        (
            1.0e8,
            Complex64::new(-1.860_118_827_445e-4, 5.388_843_440_055e-6),
            Complex64::new(0.0, -1.587_664_565_478e-5),
            Complex64::new(1.860_118_827_445e-4, 8.386_413_194_165e-6),
            Complex64::new(0.0, 2.101_389_019_257e-6),
        ),
        (
            1.0e9,
            Complex64::new(-1.860_118_827_445e-4, 5.388_843_440_055e-5),
            Complex64::new(0.0, -1.587_664_565_478e-4),
            Complex64::new(1.860_118_827_445e-4, 8.386_413_194_165e-5),
            Complex64::new(0.0, 2.101_389_019_257e-5),
        ),
    ];

    for (result, (freq, vd, vg, vs, vb)) in results.iter().zip(oracle) {
        assert_abs_or_rel_close(
            "Xyce EKV26 AC frequency",
            result.frequency,
            freq,
            1.0e-12,
            1.0e-6,
        );
        assert_complex_abs_or_rel_close(
            &format!("Xyce EKV26 AC I(VD) at {freq:.3e} Hz"),
            ac_branch_current(result, "vd"),
            vd,
            2.0e-4,
            2.0e-10,
        );
        assert_complex_abs_or_rel_close(
            &format!("Xyce EKV26 AC I(VG) at {freq:.3e} Hz"),
            ac_branch_current(result, "vg"),
            vg,
            2.0e-4,
            2.0e-10,
        );
        assert_complex_abs_or_rel_close(
            &format!("Xyce EKV26 AC I(VS) at {freq:.3e} Hz"),
            ac_branch_current(result, "vs"),
            vs,
            2.0e-4,
            2.0e-10,
        );
        assert_complex_abs_or_rel_close(
            &format!("Xyce EKV26 AC I(VB) at {freq:.3e} Hz"),
            ac_branch_current(result, "vb"),
            vb,
            2.0e-4,
            2.0e-10,
        );
    }
}

#[test]
fn ekv26_level260_nmos_idvd_matches_xyce710_selected_rows() {
    // Xyce 7.10 `EKV26/test_ekv26_nmos.cir.prn`, printed as `ID(Mfoo)`.
    for (vg, vd, expected_id) in [
        (1.0, 0.1, 4.477_071_06e-5),
        (1.0, 1.0, 1.847_307_89e-4),
        (1.4, 1.0, 2.104_232_51e-4),
        (1.8, 3.0, 2.593_874_94e-4),
        (3.0, 3.0, 3.432_412_38e-4),
    ] {
        let deck = ekv26_nmos_op_deck(vg, vd);
        let netlist = Netlist::parse(&deck).expect("EKV26 selected-row deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .expect("EKV26 LEVEL=260 NMOS DC operating point solves");
        let got = branch_current(&result, "vdmon");
        assert_abs_or_rel_close(
            &format!("Xyce EKV26 NMOS V(G)={vg:.1} V(D)={vd:.1} ID(Mfoo)"),
            got,
            expected_id,
            2.0e-3,
            5.0e-12,
        );
    }
}

/// Compare at equal thermal voltage. Each column is XyceNF 7.10.0's
/// I(VDMON) from .dc v1 0.1 1.0 0.3 at precision 15 with TEMP = TNOM.
/// The first is the original 27 C sweep. The second uses 27.00858064661901 C
/// in Xyce to match SI kT/q at 27 C. Setting TNOM along with TEMP keeps
/// the EKV temperature ratio at one and the temperature difference at zero.
#[test]
fn ekv26_level260_matches_xyce710_at_equal_thermal_voltage() {
    let si = 1.380_649e-23 / 1.602_176_634e-19;
    let xyce = 1.380_622_6e-23 / 1.602_191_8e-19;
    for (vg, archived, matched) in [
        (0.1, 1.162_100_222_177_459e-4, 1.162_097_842_494_586e-4),
        (0.4, 1.404_324_478_290_137e-4, 1.404_321_799_425_978e-4),
        (0.7, 1.633_932_910_095_631e-4, 1.633_930_026_315_279e-4),
        (1.0, 1.847_307_885_256_343e-4, 1.847_304_878_258_794e-4),
    ] {
        for (temperature, expected_id) in [(300.15 * xyce / si, archived), (300.15, matched)] {
            let celsius = temperature - 273.15;
            let deck = ekv26_nmos_op_deck(vg, 1.0)
                .replace("TNOM = 27.00", &format!("TNOM = {celsius}"))
                .replace("temp=27 ", &format!("temp={celsius} "));
            let netlist = Netlist::parse(&deck).expect("EKV26 Xyce-dialect deck parses");
            let result = Engine::new(SimulationConfig {
                temperature,
                spice_dialect: SpiceDialect::Xyce,
                ..Default::default()
            })
            .run_dc_op(&netlist)
            .expect("EKV26 LEVEL=260 NMOS solves in the Xyce dialect");
            assert_abs_or_rel_close(
                &format!("EKV26 NMOS T={temperature} K V(G)={vg:.1} V(D)=1.0 ID(Mfoo)"),
                branch_current(&result, "vdmon"),
                expected_id,
                1.0e-10,
                0.0,
            );
        }
    }
}

#[test]
fn ekv26_level260_exact_zero_inert_model_params_match_xyce710_selected_row() {
    let model = EKV26_NMOS_MODEL.replace(
        ".MODEL N NMOS (",
        ".MODEL N NMOS (\n+ FNOIMOD=0\n+ NOIA=0\n+ CGSO=0\n+ CGDO=0\n+ CGBO=0",
    );
    let deck = ekv26_nmos_op_deck(1.0, 1.0).replace(EKV26_NMOS_MODEL, &model);
    let netlist = Netlist::parse(&deck).expect("EKV26 zero inert-param deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("EKV26 LEVEL=260 exact-zero inert model params solve");
    let got = branch_current(&result, "vdmon");

    // XyceNF 7.10.0 accepts these unsupported EKV26 model parameters as
    // ignored when their values are zero, so the selected row stays on the
    // baseline current.
    assert_abs_or_rel_close(
        "Xyce EKV26 exact-zero inert model params V(G)=1.0 V(D)=1.0 ID(Mfoo)",
        got,
        1.847_307_89e-4,
        2.0e-3,
        5.0e-12,
    );
}

#[test]
fn ekv26_level260_pmos_idvd_matches_xyce710_selected_rows() {
    // Xyce 7.10 `EKV26/test_ekv26_pmos.cir.prn`, printed as `ID(Mfoo)`.
    for (vg, vd, expected_id) in [
        (-3.0, -0.1, -2.400_109_17e-6),
        (-3.0, -1.0, -2.968_808_15e-6),
        (-3.4, -1.0, -1.814_617_37e-5),
        (-4.2, -3.0, -7.439_167_50e-5),
        (-5.0, -3.0, -1.416_728_14e-4),
    ] {
        let deck = ekv26_pmos_op_deck(vg, vd);
        let netlist = Netlist::parse(&deck).expect("EKV26 PMOS selected-row deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .expect("EKV26 LEVEL=260 PMOS DC operating point solves");
        let got = branch_current(&result, "vdmon");
        assert_abs_or_rel_close(
            &format!("Xyce EKV26 PMOS V(G)={vg:.1} V(D)={vd:.1} ID(Mfoo)"),
            got,
            expected_id,
            2.0e-3,
            5.0e-12,
        );
    }
}

#[test]
fn ekv26_level260_inverter_transient_matches_xyce710_selected_rows() {
    let deck = r#"* Xyce Regression EKV26/inverter_transient_ekv26.cir
.model nmos1 nmos level=260 TNOM=27
.model pmos1 pmos level=260 TNOM=27
vdd supply 0 dc 3.0
vsig vi 0 dc 0.5 sin (0 2.5 1MEG)
.subckt mg_inv vin vout vdd gnd
Mp1 vout vin vdd vdd pmos1 W=1u L=1u AD=1e-12 AS=1e-12 PS=2e-6 PD=2e-6
Mn1 vout vin gnd gnd nmos1 W=1u L=1u AD=1e-12 AS=1e-12 PS=2e-6 PD=2e-6
.ends
Xinv1 vi 1 supply 0 mg_inv
R1 1 0 1MEG
.tran 10n 5u
.end
"#;
    let reference = [
        (0.0, 0.000_000_00, 2.991_529_90),
        (7.0e-8, 1.064_448_23, 2.942_416_83),
        (1.226_225_85e-7, 1.741_164_27, 2.618_478_71),
        (1.448_549_91e-7, 1.973_990_63, 1.786_921_49),
        (1.526_429_21e-7, 2.046_664_35, 9.880_835_99e-1),
        (2.519_420_90e-7, 2.499_813_88, 1.919_379_01e-1),
        (3.509_088_54e-7, 2.014_118_19, 1.326_321_08),
        (3.704_549_35e-7, 1.817_522_29, 2.513_865_74),
    ];

    let netlist = Netlist::parse(deck).expect("EKV26 inverter transient deck parses");
    let config = SimulationConfig {
        locked_time_grid: Some(Arc::new(
            reference.iter().skip(1).map(|row| row.0).collect(),
        )),
        ..SimulationConfig::default()
    };
    let result = Engine::new(config)
        .run_tran(&netlist, 5.0e-6, 10.0e-9)
        .expect("EKV26 inverter transient solves");
    let vi = result
        .try_voltage_waveform_named("vi")
        .unwrap_or_else(|| panic!("missing VI waveform in {:?}", result.node_names));
    let vout = result
        .try_voltage_waveform_named("1")
        .unwrap_or_else(|| panic!("missing output waveform in {:?}", result.node_names));

    for &(time, expected_vi, expected_vout) in &reference {
        let got_vi = interpolate(&result.time, vi, time);
        let got_vout = interpolate(&result.time, vout, time);
        assert_abs_or_rel_close(
            &format!("Xyce EKV26 inverter transient V(VI) at {time:.3e}s"),
            got_vi,
            expected_vi,
            1.0e-4,
            2.0e-5,
        );
        assert_abs_or_rel_close(
            &format!("Xyce EKV26 inverter transient V(1) at {time:.3e}s"),
            got_vout,
            expected_vout,
            2.0e-2,
            2.0e-2,
        );
    }
}

#[test]
fn ekv26_level260_gate_displacement_current_matches_xyce26_charge_oracle() {
    let deck = format!(
        "* Xyce EKV 2.6 Verilog-A intrinsic terminal-charge oracle\n\
         .options temp=27 gmin=0\n\
         {EKV26_NMOS_MODEL}\n\
         M1 D G S B n W=10u L=1u AS=0 AD=0 PS=0 PD=0\n\
         Vd D 0 DC 1\n\
         Vg G 0 SIN(0.8 0.1 100e6 0 0 0)\n\
         Vs S 0 DC 0\n\
         Vb B 0 DC -1\n\
         .tran 0.05n 20n\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("EKV26 gate-current transient deck parses");
    let config = SimulationConfig {
        locked_time_grid: Some(Arc::new(
            (1..=400).map(|idx| idx as f64 * 0.05e-9).collect(),
        )),
        ..SimulationConfig::default()
    };
    let result = Engine::new(config)
        .run_tran(&netlist, 20.0e-9, 0.05e-9)
        .expect("EKV26 gate-current transient solves");
    let gate = result
        .try_voltage_waveform_named("g")
        .unwrap_or_else(|| panic!("missing G waveform in {:?}", result.node_names));
    let i_vg = result
        .try_branch_current_waveform_named("vg")
        .unwrap_or_else(|| panic!("missing VG branch in {:?}", result.branch_names));

    // Hard numeric points derived from the Xyce 7.10 EKV 2.6 Verilog-A
    // intrinsic charge equations (`ddt(QG)`) for the deck above. The branch
    // current uses RSpice/Xyce voltage-source convention, so it is `-I(g)`.
    let reference = [
        (2.35e-9, 8.995_561_96e-1, -1.580_413_28e-7),
        (4.75e-9, 8.156_434_47e-1, 1.587_362_92e-6),
        (7.846_824_09e-9, 7.023_649_88e-1, -2.983_947_88e-7),
        (1.035_539_08e-8, 8.221_447_55e-1, -1.574_454_96e-6),
        (1.474_538_26e-8, 8.159_299_28e-1, 1.586_956_52e-6),
        (2.0e-8, 8.000_000_00e-1, -1.587_664_57e-6),
    ];

    for &(time, expected_gate, expected_i_vg) in &reference {
        let got_gate = interpolate(&result.time, gate, time);
        let got_i_vg = interpolate(&result.time, i_vg, time);
        assert_abs_or_rel_close(
            &format!("Xyce EKV26 gate drive V(G) at {time:.3e}s"),
            got_gate,
            expected_gate,
            1.0e-4,
            2.0e-5,
        );
        assert_abs_or_rel_close(
            &format!("Xyce EKV26 intrinsic charge I(VG) at {time:.3e}s"),
            got_i_vg,
            expected_i_vg,
            5.0e-2,
            8.0e-8,
        );
    }
}

/// Cross-coupled EKV 2.6 pair with two stable DC operating points. Which one
/// the solver reports is exactly what the `OFF` instance keyword is there to
/// decide. EKV has no ngspice counterpart, so the generic SPICE rule applies:
/// mos1load.c, b3ld.c:217, b4ld.c:316 and vdmosload.c:116 all evaluate a
/// marked instance at zero junction bias on the first load, outside any
/// compatibility gate, and the four RSpice ports of that arm agree.
fn ekv26_bistable_deck(off_instance: &str) -> String {
    let annotate = |instance: &str| {
        if instance == off_instance { " OFF" } else { "" }
    };
    format!(
        "* cross-coupled EKV26 bistable steered by the OFF keyword\n\
         {EKV26_NMOS_MODEL}\n\
         vdd vdd 0 dc 0.75\n\
         r1 vdd d1 10meg\n\
         r2 vdd d2 10meg\n\
         rs1 d1 0 10meg\n\
         rs2 d2 0 10meg\n\
         m1 d1 d2 0 0 n w=100u l=10u{}\n\
         m2 d2 d1 0 0 n w=100u l=10u{}\n\
         .op\n\
         .end\n",
        annotate("m1"),
        annotate("m2")
    )
}

/// How far `ekv_va` may sit from the branch voltages below.
///
/// The values were measured on the native EKV 2.6 port RSpice once carried, an
/// independent implementation of the same model. What this test holds is that
/// the `OFF` keyword selects the branch; `ekv_va` then settles it 3.2e-6 from
/// those values at most (measured: +1.891e-6 on the conducting drain, -3.162e-6
/// on the cut-off one, 5e-5 relative), which is the two implementations' own
/// residual on this model and two orders tighter than the 2e-3 relative window
/// the Xyce `ID(VD)` oracle rows above run under. The bound keeps 3x margin on
/// that and still sits ~33000x inside the 0.335 V gap between the branches, so
/// no wrong-branch regression can hide in it.
const OFF_BRANCH_TOLERANCE: f64 = 1.0e-5;

fn ekv26_dc_node_voltage(deck: &str, node: &str) -> f64 {
    let netlist = Netlist::parse(deck).expect("EKV26 bistable deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("EKV26 bistable operating point converges");
    result
        .try_voltage_named(node)
        .unwrap_or_else(|| panic!("missing voltage for node {node}"))
}

#[test]
fn ekv26_off_keyword_selects_the_bistable_operating_point_branch() {
    // Unmarked, both drains settle on the symmetric root. Marking either
    // instance cuts it off on the first load and selects the opposite branch.
    // Until this landed the keyword was not merely dropped here, it was a
    // construction error, so any deck carrying it failed outright.
    let symmetric_d1 = ekv26_dc_node_voltage(&ekv26_bistable_deck(""), "d1");
    let symmetric_d2 = ekv26_dc_node_voltage(&ekv26_bistable_deck(""), "d2");
    // The claim is that the two drains land together, and the pair's equations
    // are symmetric, so the residual here is rounding, not solver accuracy:
    // 2.2e-16 measured, against the 3e-4 a `RELTOL` of 1e-3 would allow at this
    // node. A bound seven orders above the measured residual and five below the
    // convergence contract still catches a pair that has split.
    assert!(
        (symmetric_d1 - symmetric_d2).abs() < 1.0e-9,
        "unmarked pair left the symmetric root: d1 {symmetric_d1}, d2 {symmetric_d2}"
    );
    // The symmetric root is the pair's *unstable* equilibrium, so its last
    // digits are set by the host libm rather than by this port: glibc's
    // exp/log/pow put it 5.5e-7 (1.8 ppm) from where MSVCRT does, bit-stable on
    // each. The 1e-5 window is still ~7500x inside the 0.0748 gap to the
    // nearest stable branch, so a wrong-branch regression cannot hide in it.
    assert!(
        (symmetric_d1 - 0.299_884_9).abs() < 1.0e-5,
        "unmarked symmetric root moved: {symmetric_d1}"
    );

    let m1_off_d1 = ekv26_dc_node_voltage(&ekv26_bistable_deck("m1"), "d1");
    let m1_off_d2 = ekv26_dc_node_voltage(&ekv26_bistable_deck("m1"), "d2");
    let m2_off_d1 = ekv26_dc_node_voltage(&ekv26_bistable_deck("m2"), "d1");
    let m2_off_d2 = ekv26_dc_node_voltage(&ekv26_bistable_deck("m2"), "d2");

    for (label, got, expected) in [
        ("m1 OFF d1", m1_off_d1, 0.374_714_415_0),
        ("m1 OFF d2", m1_off_d2, 0.039_654_175_9),
        ("m2 OFF d1", m2_off_d1, 0.039_654_175_9),
        ("m2 OFF d2", m2_off_d2, 0.374_714_415_0),
    ] {
        assert!(
            (got - expected).abs() < OFF_BRANCH_TOLERANCE,
            "{label}: got {got} expected {expected}"
        );
    }

    // Opposite branches, not merely two values near a reference: a regression
    // back to the symmetric root would otherwise have to be caught by tolerance
    // alone.
    assert!(
        m1_off_d1 - m1_off_d2 > 0.3 && m2_off_d2 - m2_off_d1 > 0.3,
        "each marking must cut its own device off: m1 OFF ({m1_off_d1}, {m1_off_d2}), \
         m2 OFF ({m2_off_d1}, {m2_off_d2})"
    );
}

/// A LEVEL=260 card's instance tail: the keys `ekv_va` or the engine can
/// honour reach the device, a key with no meaning to either is named and
/// dropped, and a key whose meaning would be lost is refused by name.
///
/// A refusal has to say which key, on which card, and why: never fail as an
/// unknown parameter naming a token the deck did not contain, and never drop a
/// key that would change the answer in silence.
#[test]
fn ekv26_generated_route_admits_the_card_tail_it_can_honour_and_names_the_rest() {
    let solve = |tail: &str| {
        let deck = format!(
            "* generated EKV26 instance-tail admission\n\
             .options temp=27 gmin=0\n\
             {EKV26_NMOS_MODEL}\n\
             vd d 0 dc 0.5\n\
             vg g 0 dc 0.5\n\
             m1 d g 0 0 n w=10u l=1u{tail}\n\
             .op\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("EKV26 admission deck parses");
        Engine::new(SimulationConfig::default()).run_dc_op(&netlist)
    };

    solve(" OFF").expect("the generated route accepts the OFF keyword");
    solve(" m=2").expect("instance multiplicity reaches the generated route");
    solve(" as=1e-12 ad=1e-12 ps=2e-6 pd=2e-6")
        .expect("declared geometry keys reach the generated route");

    // An instance temperature is the engine's to apply rather than the
    // module's to declare: the generated device carries its own temperature
    // setter, so these keys heat this one transistor and the drain current
    // moves with them.
    let drain = |result: &SimulationResult| {
        result
            .branch_current_named("vd")
            .unwrap_or_else(|| panic!("missing vd branch in {:?}", result.branch_names))
    };
    let nominal = drain(&solve("").expect("the bare card solves"));
    for tail in [" TEMP=85", " DTEMP=58"] {
        let heated = solve(tail).unwrap_or_else(|error| {
            panic!("'{tail}' sets this instance's temperature, not the deck's: {error}")
        });
        assert!(
            (drain(&heated) - nominal).abs() > 0.0,
            "'{tail}' must reach the device: it drew the same current as the 27 C card"
        );
    }

    // NRD sizes a series resistance EKV 2.6 does not model, so the card runs
    // without it and says so once, as QSPICE says it of any MOS card.
    let (solved, warnings) =
        crate::log_capture::lines_logged(log::LevelFilter::Warn, || solve(" NRD=3"));
    let with_nrd = drain(&solved.expect("a card naming NRD still solves"));
    assert_eq!(with_nrd, nominal, "NRD must not reach the device");
    let notice = "Ignoring unknown instance parameter \"NRD\" of device m1.";
    assert_eq!(
        warnings
            .iter()
            .filter(|line| line.eq_ignore_ascii_case(notice))
            .count(),
        1,
        "NRD must be named once, got: {warnings:?}"
    );

    let message = solve(" IC=0.2,0.3")
        .expect_err("ekv_va has no entry point for instance IC=")
        .to_string();
    for fragment in ["M1", "IC=", "ekv_va"] {
        assert!(
            message.contains(fragment),
            "' IC=0.2,0.3' must be refused naming '{fragment}', got: {message}"
        );
    }
}

/// One EKV 2.6 transistor's `.noise` contribution table: M1 as one device with
/// one row per physical mechanism.
///
/// The ranked contributor table is what an analyst reads first and what a
/// frontend persists verbatim, so its rows are part of the model's observable
/// behaviour rather than a debug view. `ekv_va` exports the channel thermal and
/// the flicker mechanisms across the drain-source pair, so it has to present M1
/// as one device with one row per mechanism, resolve a whole-device `DNO(M1)`
/// probe by summing them, and integrate to the output-referred power below.
///
/// The code generator composes the mechanism names out of the Verilog-A
/// module's node and label names, which is what keeps them unique across a
/// module exporting thirteen of them, so the rows are matched by what they
/// contain rather than by spelling.
///
/// Compiling the generated catalog without `veriloga-builtins-noise` leaves
/// its models with no noise blocks at all, so the test needs that feature.
#[cfg(feature = "veriloga-builtins-noise")]
#[test]
fn ekv26_noise_contribution_table_names_m1_once_per_mechanism() {
    use rspice_core::analysis::{
        IntegratedNoise, NoiseContributionKind, NoiseContributionProbe,
        is_persistable_noise_mechanism,
    };

    // `ekv_va` settles 3.8e-8 (relative) from the value below, which the native
    // EKV 2.6 port RSpice once carried produced; this window is five times that
    // and four orders tighter than the 2e-3 relative window the Xyce ID(VD)
    // oracle rows already run under.
    const EKV26_NOISE_BAND_TOLERANCE: f64 = 2.0e-7;
    /// Output-referred noise power under M1 integrated over the band, in V^2,
    /// each source integrated step by step as a power law the way SPICE
    /// integrates noise.
    const EXPECTED_M1_BAND_POWER: f64 = 1.331_436_693_809_212_3e-7;

    let deck = "* EKV 2.6 noise contribution table\n\
         .options temp=27 gmin=0\n\
         .model n nmos (level=260 tnom=27 cox=2e-3 xj=300n vto=0.5 tcv=0\n\
         + gamma=0 phi=0.5 kp=150u bex=0 theta=0 e0=0 ucrit=2e6 ucex=0\n\
         + lambda=0 dl=0 dw=0 weta=0 leta=0 q0=0 lk=0.4u iba=0\n\
         + ibb=400meg ibbt=0 ibn=1 rsh=0 hdif=0 avto=1u akp=1u agamma=1u\n\
         + kf=2e-22 af=1.3)\n\
         vdd dd 0 dc 2\n\
         vin g 0 dc 0.8 ac 1\n\
         rl dd d 10k\n\
         m1 d g 0 0 n w=10u l=1u as=0 ad=0 ps=0 pd=0\n\
         .end\n";
    let netlist = Netlist::parse(deck).expect("EKV26 noise deck parses");
    let frequencies: Vec<f64> = (0..=40)
        .map(|index| 10.0_f64.powf(1.0 + f64::from(index) / 10.0))
        .collect();
    let results = Engine::new(SimulationConfig::default())
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "d",
            None,
            "vin",
            &frequencies,
            300.15,
            &rspice_core::NoAbort,
        )
        .expect("EKV26 noise analysis runs");

    let whole_device = results
        .last()
        .expect("the sweep produced at least one point")
        .contribution(&NoiseContributionProbe {
            kind: NoiseContributionKind::Output,
            device: "m1".to_string(),
            mechanism: None,
        })
        .expect("DNO(M1) resolves the transistor by the name the deck gave it");
    assert!(
        whole_device.is_finite() && whole_device > 0.0,
        "a biased EKV26 must contribute output noise, got {whole_device:e}"
    );

    let summary = IntegratedNoise::new(results).contribution_summary();
    let m1 = summary
        .iter()
        .filter(|row| row.device_name.eq_ignore_ascii_case("m1"))
        .collect::<Vec<_>>();
    assert_eq!(
        m1.len(),
        2,
        "M1 ranks as one device with one row per mechanism; got {:?}",
        summary
            .iter()
            .map(|row| (row.device_name.as_str(), row.mechanism.as_str()))
            .collect::<Vec<_>>()
    );
    for row in &m1 {
        assert!(
            is_persistable_noise_mechanism(&row.mechanism),
            "'{}' is a mechanism no saved result can be written with",
            row.mechanism
        );
        assert!(
            row.integrated_power.is_finite() && row.integrated_power > 0.0,
            "{} must carry power, got {:e}",
            row.mechanism,
            row.integrated_power
        );
    }
    let mechanisms = m1
        .iter()
        .map(|row| row.mechanism.to_ascii_lowercase())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(mechanisms.len(), 2, "the two rows are distinct mechanisms");
    assert!(
        mechanisms.iter().any(|name| name.contains("thermal")),
        "one row is the channel thermal mechanism: {mechanisms:?}"
    );
    assert!(
        mechanisms.iter().any(|name| name.contains("flicker")),
        "one row is the flicker mechanism: {mechanisms:?}"
    );

    let band_power: f64 = m1.iter().map(|row| row.integrated_power).sum();
    let relative = (band_power - EXPECTED_M1_BAND_POWER).abs() / EXPECTED_M1_BAND_POWER;
    assert!(
        relative <= EKV26_NOISE_BAND_TOLERANCE,
        "M1 band power moved: got {band_power:e}, want {EXPECTED_M1_BAND_POWER:e}, \
         rel {relative:.3e}"
    );
}

/// A LEVEL=260 card's TEMP is the device temperature in Celsius, as Xyce reads
/// it, and TRISE beside it changes nothing.
///
/// Rows are XyceNF 7.10's I(Vdd) on this deck with the fragment added to the
/// card's LEVEL line. TEMP=50 gives Xyce's `.options device temp=50` answer
/// and TEMP=323.15 runs the device at 323.15 C, so the value is Celsius and
/// not kelvin. TRISE=23 on its own heats the 27 C device to the same 50 C.
#[test]
fn ekv26_level260_card_temp_is_celsius_as_xyce_reads_it() {
    for (card, expected) in [
        ("", -1.959_272_084_991e-4),
        ("TEMP=50", -1.753_248_902_520e-4),
        ("TEMP=323.15", -7.468_233_708_967e-5),
        ("TEMP=50 TRISE=10", -1.753_248_902_520e-4),
        ("TRISE=23", -1.753_248_902_520e-4),
    ] {
        let model = EKV26_NMOS_MODEL.replace("+ LEVEL  = 260", &format!("+ LEVEL  = 260 {card}"));
        let deck = format!(
            "* EKV26 card temperature\n\
             V1 g 0 1\n\
             Rl vdd d 2k\n\
             Vdd vdd 0 3\n\
             Mfoo d g 0 0 N L=.35u W=.8u\n\
             {model}\n\
             .op\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("EKV26 card temperature deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("'{card}' solves: {error}"));
        assert_abs_or_rel_close(
            &format!("Xyce EKV26 card '{card}' I(Vdd)"),
            branch_current(&result, "vdd"),
            expected,
            1.0e-5,
            0.0,
        );
    }
}

/// A card's M is M identical devices in parallel, in every dialect: each
/// current and charge of one device, times M. LTspice and QSPICE run this
/// card, as their EKV LEVEL=12, at exactly twice and four times the M=1 drain
/// current for M=2 and M=4. Xyce hands M to the module, whose own M multiplies
/// only the junction diodes and the narrow-channel term, so a Xyce LEVEL=260
/// card with M other than 1 differs from Xyce on purpose.
#[test]
fn ekv26_m_is_that_many_devices_in_parallel_in_every_dialect() {
    use rspice_core::engine::SpiceDialect;
    let solve = |dialect: SpiceDialect, m: u32| {
        let deck = format!(
            "* EKV26 multiplicity\n\
             .options gmin=0\n\
             .model nek NMOS(LEVEL=260 VTO=0.5 KP=100u GAMMA=0.6 PHI=0.7)\n\
             VG g 0 DC 1 AC 1\n\
             VD d 0 1\n\
             M1 d g 0 0 nek L=1u W=10u M={m}\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("EKV26 multiplicity deck parses");
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let op = engine
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{dialect:?} M={m} solves: {error}"));
        let ac = engine
            .run_ac(&netlist, &[1.0e9])
            .unwrap_or_else(|error| panic!("{dialect:?} M={m} AC solves: {error}"));
        (branch_current(&op, "vd"), ac_branch_current(&ac[0], "vg"))
    };
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Xyce] {
        let (drain, gate) = solve(dialect, 1);
        assert!(drain.abs() > 1.0e-6, "{dialect:?} M=1 conducts: {drain:e}");
        assert!(
            gate.im.abs() > 0.0,
            "{dialect:?} M=1 has gate charge: {gate}"
        );
        for m in [2, 4] {
            let (drain_m, gate_m) = solve(dialect, m);
            let m = f64::from(m);
            assert_abs_or_rel_close(
                &format!("{dialect:?} M={m} I(VD)"),
                drain_m,
                m * drain,
                1.0e-12,
                0.0,
            );
            assert_complex_abs_or_rel_close(
                &format!("{dialect:?} M={m} AC I(VG)"),
                gate_m,
                gate * m,
                1.0e-12,
                0.0,
            );
        }
    }
}

/// A card's M is the multiplicity of every instance that gives none of its
/// own, as Xyce takes an EKV 2.6 card's M (`xyceAlsoModel`) for the instance
/// value; an instance's M overrides it. Both are that many devices in
/// parallel, in every dialect.
#[test]
fn ekv26_model_card_m_is_the_multiplicity_of_instances_that_give_none() {
    use rspice_core::engine::SpiceDialect;
    let drain = |dialect: SpiceDialect, card_m: &str, instance_m: &str| {
        let deck = format!(
            "* EKV26 model-card multiplicity\n\
             .options gmin=0\n\
             .model nek NMOS(LEVEL=260 VTO=0.5 KP=100u GAMMA=0.6 PHI=0.7{card_m})\n\
             VG g 0 1\n\
             VD d 0 1\n\
             M1 d g 0 0 nek L=1u W=10u{instance_m}\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("EKV26 model-card M deck parses");
        let op = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| {
                panic!("{dialect:?} card{card_m} instance{instance_m}: {error}")
            });
        branch_current(&op, "vd")
    };
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Xyce] {
        let one = drain(dialect, "", "");
        for (card_m, instance_m, m) in [(" M=2", "", 2.0), (" M=3", " M=2", 2.0)] {
            assert_abs_or_rel_close(
                &format!("{dialect:?} card{card_m} instance{instance_m} I(VD)"),
                drain(dialect, card_m, instance_m),
                m * one,
                1.0e-12,
                0.0,
            );
        }
    }
}
