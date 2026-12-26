//! A MOS LEVEL=301 card runs on the generated EKV3 302.00 module (`ekv3_rf`)
//! with Xyce's defaults, and keeps the DC and noise answers it was pinned to:
//! ngspice's OSDI `ekv3_rf` and Xyce 7.10's VANOISE regression deck.

use rspice_core::Value;
#[cfg(feature = "veriloga-builtins-noise")]
use rspice_core::analysis::NoiseResult;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

const EKV3_NMOS150_MODEL: &str = r#"
.MODEL NMOS150 NMOS
+ LEVEL=301
+ SIGN = 1 TG = -1
+ SCALE = 1.0 XL = 0.0 XW = 0.0
+ COX = 8.58E-3 GAMMAG = 18.4 AQMA = 0.0 AQMI = 0.0 ETAQM = 0.75
+ VTO = 400.0E-3 PHIF = 450.0E-3 GAMMA = 300.0E-3 XJ = 30.0E-9 N0 = 1.025
+ KP = 390.0E-6 E0 = 438.0E+6 E1 = 159.0E+6 ETA = 0.57 ZC = 1.0E-6 THC = 0.0
+ PDITS = 2.58E-6 PDITSD = 0.91 PDITSL = 0.0 FPROUT = 1.85E+6 DDITS = 0.1
+ AVTO = 0.0 AKP = 0.0 AGAMMA = 0.0
+ UCRIT = 5.0E+6 DELTA = 1.5 LAMBDA = 0.5 ACLM = 0.85
+ DL = -16.7E-9 DLC = -23.0E-9 WDL = 0.0 LL = 0.0 LLN = 1.0 DW = -45.3E-9 DWC = 0.0 LDW = 0.0
+ LETA0 = 1.0E+6 LETA = 1.3 LETA2 = 0.0 WETA = 1.0 NCS = 0.5
+ ETAD = 0.75 SIGMAD = 1.0
+ LR = 100E-9 QLR = 580E-6 NLR = 100.0E-3 FLR = 2
+ WR = 80.0E-9 QWR = 500.0E-6 NWR = 12.0E-3
+ RLX = 170.0E-6
+ LOV = 25.0E-9 GAMMAOV = 5.0 VFBOV = 0.0 KJF = 150.0E-12 CJF = 300.0E-3
+ KG = 50.0E-6 XB = 5.5 EB = 21.0E+9 LOVIG = 40.0E-12
+ TNOM = 30.0 TCV = 600.0E-6 BEX = -1.6 TE0EX = -4.15 TE1EX = 0.0 TETA = 2.0E-3
+ UCEX = 1.2 TLAMBDA = 0.15 TCVL = 0.0 TCVW = 0.0 TCVWL = 0.0
"#;

#[cfg(feature = "veriloga-builtins-noise")]
fn ekv3_vanoise_deck() -> String {
    format!(
        "Test of EKV3 LEVEL=301 VANOISE regression subset\n\
         {EKV3_NMOS150_MODEL}\n\
         M1 D G S B NMOS150 W=150e-9 L=150e-9 NF=1\n\
         Vg G Ga DC 0.5 AC 1\n\
         Vgprobe 0 Ga 0\n\
         Vd 1 Da DC 1\n\
         Ldrain 1 D 1m\n\
         Cdrain D 0 1m\n\
         Vdprobe 0 Da 0\n\
         Vs S Sa DC 0\n\
         Vsprobe 0 Sa 0\n\
         Vb B Ba DC 0\n\
         Vbprobe 0 Ba 0\n\
         .options temp=25\n\
         .noise V(D) vg dec 11 1k 100g 1\n\
         .end\n"
    )
}

fn ekv3_nmos150_dc_deck(vg: Value, vd: Value) -> String {
    format!(
        "* VA-Models EKV3 NMOS150 RF OSDI external DC row\n\
         {EKV3_NMOS150_MODEL}\n\
         Vd d 0 DC {vd:.12e}\n\
         Vg g 0 DC {vg:.12e}\n\
         Vs s 0 DC 0\n\
         Vb b 0 DC 0\n\
         M1 d g s b NMOS150 W=150e-9 L=150e-9 NF=1\n\
         .options temp=25 gmin=0\n\
         .op\n\
         .end\n"
    )
}

#[test]
fn ekv3_level301_nmos150_dc_current_matches_ngspice_osdi_ekv3_rf_rows() {
    let rows = [
        (0.5, 1.0, 3.164_623_942_271_49e-6),
        (1.0, 0.1, 8.372_083_282_727_98e-6),
        (1.0, 1.0, 2.754_527_647_453_78e-5),
        (2.0, 1.0, 8.760_470_101_567_31e-5),
        (3.3, 5.0, 2.165_371_936_726_9e-4),
    ];
    for (vg, vd, expected_id) in rows {
        assert_ekv3_dc_id_matches_ngspice_osdi_ekv3_rf(vg, vd, expected_id);
    }
}

fn assert_ekv3_dc_id_matches_ngspice_osdi_ekv3_rf(vg: Value, vd: Value, expected_id: Value) {
    let deck = ekv3_nmos150_dc_deck(vg, vd);
    let netlist = Netlist::parse(&deck).expect("EKV3 DC RF oracle deck parses");
    // GMIN is off, so the drain supply carries exactly the drain current.
    let got = -engine()
        .run_dc_op(&netlist)
        .expect("EKV3 LEVEL=301 DC op solves")
        .branch_current_named("vd")
        .expect("drain supply current");

    // Frozen from ngspice 46 running VA-Models `ekv3_rf` through OpenVAF/OSDI
    // at temp=25 with the 150 nm NMOS card.
    assert_abs_or_rel_close(
        &format!("ngspice OSDI EKV3 RF NMOS150 ID at VGS={vg} V, VDS={vd} V"),
        got,
        expected_id,
        2.0e-6,
        5.0e-12,
    );
}

#[cfg(feature = "veriloga-builtins-noise")]
#[test]
fn ekv3_level301_vanoise_totals_match_xyce710_selected_rows() {
    let deck = ekv3_vanoise_deck();
    let netlist = Netlist::parse(&deck).expect("EKV3 VANOISE deck parses");
    // Xyce 7.10 refers output noise through a minimum squared gain of
    // 1e-20. This deck's 1 mF shunt drives the gain below it at 100 MHz.
    let engine = Engine::new(
        SimulationConfig::default().with_spice_dialect(rspice_core::SpiceDialect::Xyce),
    );
    let circuit = engine
        .build_circuit(&netlist)
        .unwrap_or_else(|err| panic!("EKV3 LEVEL=301 circuit should build: {err}"));
    let output = circuit
        .get_node_by_name("d")
        .expect("missing EKV3 output node D");
    let frequencies = [1.0e3, 1.0e6, 1.0e8, 1.0e9, 1.0e11];
    let results = engine
        .run_noise_with_input_source(&netlist, output, None, "vg", &frequencies, 298.15)
        .unwrap_or_else(|err| panic!("EKV3 LEVEL=301 noise should run: {err}"));

    let native = Engine::new(SimulationConfig::default())
        .run_noise_with_input_source(&netlist, output, None, "vg", &frequencies, 298.15)
        .expect("native EKV3 input referral");
    assert_eq!(native.len(), frequencies.len());
    assert_eq!(results.len(), frequencies.len());
    for (xyce, physical) in results.iter().zip(&native) {
        assert_eq!(xyce.input_referral_capped(), xyce.frequency >= 1e8);
        assert!(!physical.input_referral_capped());
        assert!(physical.input_gain_magnitude > 0.0);
        assert_abs_or_rel_close(
            "native EKV3 output noise",
            physical.output_noise_density,
            xyce.output_noise_density,
            1e-10,
            0.0,
        );
        assert_abs_or_rel_close(
            "native EKV3 referred noise times physical gain",
            physical.input_referred_rms() * physical.input_gain_magnitude,
            physical.output_noise_density.sqrt(),
            1e-12,
            0.0,
        );
    }

    // The full model sits 0.9e-3 to 1.4e-3 from Xyce up to 1 GHz, and 2.2e-3
    // (input) and 1.5e-3 (output) at 100 GHz. Xyce's EKV3 is not 302.00: it
    // lacks 302.00's alternative flicker-noise parameters (LFNOI, NT, ALPHAC,
    // ALPHAH, ECN, SDR), so the last row is held to 2.5e-3.
    let oracle = [
        (1.0e3, 2.431_120_85e-8, 2.290_206_89e-9, 2.0e-3),
        (1.0e6, 2.431_120_85e-8, 2.251_367_38e-11, 2.0e-3),
        (1.0e8, 1.068_241_76e-8, 1.044_992_16e-12, 2.0e-3),
        (1.0e9, 1.068_243_58e-9, 2.251_369_93e-13, 2.0e-3),
        (1.0e11, 1.086_434_03e-11, 1.056_822_96e-14, 2.5e-3),
    ];
    for (result, (freq, xyce_sqrt_inoise, xyce_cuberoot_onoise, rel_tol)) in
        results.iter().zip(oracle)
    {
        assert_abs_or_rel_close(
            "EKV3 VANOISE frequency",
            result.frequency,
            freq,
            1.0e-12,
            1.0e-6,
        );
        assert_noise_row(
            result,
            freq,
            (xyce_sqrt_inoise, xyce_cuberoot_onoise),
            rel_tol,
        );
    }
}

#[cfg(feature = "veriloga-builtins-noise")]
fn assert_noise_row(
    result: &NoiseResult,
    freq: Value,
    (xyce_sqrt_inoise, xyce_cuberoot_onoise): (Value, Value),
    rel_tol: Value,
) {
    assert_abs_or_rel_close(
        &format!("Xyce EKV3 sqrt(INOISE) at {freq:.3e} Hz"),
        result.input_referred_rms(),
        xyce_sqrt_inoise,
        rel_tol,
        1.0e-14,
    );
    assert_abs_or_rel_close(
        &format!("Xyce EKV3 cbrt(ONOISE) at {freq:.3e} Hz"),
        result.output_noise_density.cbrt(),
        xyce_cuberoot_onoise,
        rel_tol,
        1.0e-16,
    );
}

fn assert_abs_or_rel_close(
    what: &str,
    got: Value,
    reference: Value,
    rel_tol: Value,
    abs_tol: Value,
) {
    let abs = (got - reference).abs();
    let rel = abs / reference.abs().max(abs_tol);
    assert!(
        abs <= abs_tol || rel <= rel_tol,
        "{what}: rspice={got:.9e} xyce={reference:.9e} abs={abs:.3e} rel={rel:.3e}"
    );
}

/// Cross-coupled EKV3 pair with three DC roots: one symmetric and two
/// asymmetric ones. The devices are the 150 nm card at W=L=150 nm, so the
/// network carries the loop gain: a 50 kΩ pull-up against a 200 kΩ pull-down
/// puts the symmetric root just above VTO, where gm times the load is well over
/// one. A nodeset picks an asymmetric root.
fn ekv3_bistable_deck(nodeset: &str) -> String {
    format!(
        "* cross-coupled EKV3 bistable\n\
         {EKV3_NMOS150_MODEL}\n\
         vdd vdd 0 dc 1.0\n\
         r1 vdd d1 50k\n\
         r2 vdd d2 50k\n\
         rs1 d1 0 200k\n\
         rs2 d2 0 200k\n\
         m1 d1 d2 0 0 NMOS150 W=150e-9 L=150e-9 NF=1\n\
         m2 d2 d1 0 0 NMOS150 W=150e-9 L=150e-9 NF=1\n\
         {nodeset}\n\
         .options temp=25\n\
         .op\n\
         .end\n"
    )
}

fn ekv3_dc_node_voltages(deck: &str) -> (Value, Value) {
    let netlist = Netlist::parse(deck).expect("EKV3 bistable deck parses");
    let result = engine()
        .run_dc_op(&netlist)
        .expect("EKV3 bistable operating point converges");
    let voltage = |node: &str| {
        result
            .try_voltage_named(node)
            .unwrap_or_else(|| panic!("missing voltage for node {node}"))
    };
    (voltage("d1"), voltage("d2"))
}

/// The pair's three operating points are where the deleted native 150 nm slice
/// pinned them, to the microvolt.
#[test]
fn ekv3_cross_coupled_pair_keeps_its_three_operating_points() {
    let (mid_d1, mid_d2) = ekv3_dc_node_voltages(&ekv3_bistable_deck(""));
    let (high_d1, low_d2) =
        ekv3_dc_node_voltages(&ekv3_bistable_deck(".nodeset V(d1)=0.8 V(d2)=0.3"));
    let (low_d1, high_d2) =
        ekv3_dc_node_voltages(&ekv3_bistable_deck(".nodeset V(d1)=0.3 V(d2)=0.8"));
    for (label, d1, d2, expected_d1, expected_d2) in [
        ("symmetric", mid_d1, mid_d2, 0.594_187, 0.594_187),
        ("d1 high", high_d1, low_d2, 0.785_675, 0.347_707),
        ("d2 high", low_d1, high_d2, 0.347_707, 0.785_675),
    ] {
        assert!(
            (d1 - expected_d1).abs() < 1.0e-5 && (d2 - expected_d2).abs() < 1.0e-5,
            "{label} root moved: d1={d1} d2={d2}"
        );
    }
}

/// Spectre's `ekv3` model family lowers to a LEVEL=301 card, so it lands on
/// the same generated module with the polarity its `type` names.
#[test]
fn a_spectre_ekv3_model_runs_on_the_generated_module() {
    let source = "simulator lang=spectre\n\
                  model nfet ekv3 type=n vto=0.4 cox=8.58m kp=390u\n\
                  model pfet ekv3 type=p vto=-0.4 cox=8.58m kp=150u\n\
                  vdd (vdd 0) vsource dc=1\n\
                  vg (g 0) vsource dc=0\n\
                  n1 (out g 0 0) nfet w=1u l=1u\n\
                  p1 (out g vdd vdd) pfet w=1u l=1u\n";
    let adapted =
        rspice_core::library::adapt_spectre_model_library(std::path::Path::new("ekv3.scs"), source)
            .expect("Spectre EKV3 fixture lowers");
    let deck = Netlist::parse(&format!("Spectre EKV3 route\n{adapted}.op\n.end\n"))
        .expect("lowered EKV3 fixture parses");
    let (solution, report) = engine()
        .run_dc_op_with_report(&deck)
        .expect("the lowered inverter solves");
    for name in ["Mn1", "Mp1"] {
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("missing operating-point entry for {name}"));
        assert!(
            entry.device_kind.eq_ignore_ascii_case("ekv3_rf"),
            "{name} runs as {}",
            entry.device_kind
        );
    }
    // With the gate low only the PMOS conducts, so the output is pulled to the
    // supply; a PMOS card run as an NMOS would be off too, leaving nothing to
    // pull it up.
    let out = solution.try_voltage_named("out").expect("V(out)");
    assert!(out > 0.95, "V(out)={out}");
}

/// An instance's M is that many devices in parallel, and so is the card's
/// where the instance gives none: the engine multiplicity scales each
/// current and charge once, and the module's own M stays at 1.
#[test]
fn ekv3_m_is_that_many_devices_in_parallel() {
    let solve = |model_tail: &str, devices: &str| {
        let deck = format!(
            "* EKV3 multiplicity\n\
             {EKV3_NMOS150_MODEL}{model_tail}\n\
             Vd d 0 DC 1\n\
             Vg g 0 DC 1 AC 1\n\
             {devices}\n\
             .options temp=25 gmin=0\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("EKV3 multiplicity deck parses");
        let engine = engine();
        let drain = engine
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{devices} solves: {error}"))
            .branch_current_named("vd")
            .expect("drain supply current");
        let ac = engine
            .run_ac(&netlist, &[1.0e9])
            .unwrap_or_else(|error| panic!("{devices} AC solves: {error}"));
        let index = ac[0]
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("vg"))
            .expect("gate supply AC current");
        (drain, ac[0].currents[index])
    };
    let device = "M1 d g 0 0 NMOS150 W=150e-9 L=150e-9 NF=1";
    let (drain_pair, gate_pair) = solve(
        "",
        &format!("{device}\nM2 d g 0 0 NMOS150 W=150e-9 L=150e-9 NF=1"),
    );
    for (model_tail, devices) in [
        ("", format!("{device} M=2")),
        ("+ M=2", device.to_string()),
        ("+ M=3", format!("{device} M=2")),
    ] {
        let (drain, gate) = solve(model_tail, &devices);
        let label = format!("card '{model_tail}', instance '{devices}'");
        assert_abs_or_rel_close(&format!("{label} I(VD)"), drain, drain_pair, 1.0e-9, 0.0);
        assert!(
            (gate - gate_pair).norm() <= 1.0e-9 * gate_pair.norm(),
            "{label} AC I(VG): {gate} against {gate_pair}"
        );
    }
}
