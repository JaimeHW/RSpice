//! Engine-level validation of native BSIM3-SOI routing.
//!
//! Xyce exposes its unified BSIMSOI3 front as MOS LEVEL=10. RSpice keeps the
//! ngspice-derived SOI ports internally as distinct native devices (55/56/57);
//! these tests ensure the Xyce-compatible level routes to a native SOI port
//! without opting into the simplified bulk-MOS approximation.

use super::waveform;

use rspice_core::NoAbort;
use rspice_core::analysis::stb::StbConfig;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;
use rspice_core::{
    Value,
    device::mosfet::b3soi::{
        common::CHARGE_Q,
        pd::{
            eval::{self, B3SoiPdBias, ModelConsts},
            params::B3SoiPdModel,
            temp::{B3SoiPdGeometry, B3SoiPdSized},
        },
    },
};
use std::collections::HashMap;
use waveform::interpolate;

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

/// The dialect a native SOI card selects its family under. LEVEL=55 is
/// ngspice's BSIM3-SOI FD, which the Best dialect runs on EKV 2.6, so a
/// LEVEL=55 card runs under the ngspice dialect; Xyce's LEVEL=10 and 56 and
/// 57 read the same under the default one.
fn soi_dialect(model_selector: &str) -> SpiceDialect {
    if model_selector.starts_with("level=55") {
        SpiceDialect::Ngspice
    } else {
        SpiceDialect::BestAvailable
    }
}

fn soi_engine(model_selector: &str) -> Engine {
    Engine::new(SimulationConfig::default().with_spice_dialect(soi_dialect(model_selector)))
}

#[test]
fn native_soi_m_matches_parallel_devices_with_series_resistance_and_self_heating() {
    for (card, alias) in [("level=55", "M"), ("level=56", "MULT"), ("level=57", "M")] {
        let engine = soi_engine(card);
        // One sweep gives both sides exactly the same transient time grid.
        let deck = format!(
            "* Parallel SOI\nVD1 d1 0 1\nVD2 d2 0 1\n\
             VG1 g1 0 PWL(0 1.2 20p 1.35) AC 1\nVG2 g2 0 PWL(0 1.2 20p 1.35) AC 1\n\
             M1 d1 g1 0 0 n1 W=10u L=1u NRD=1 NRS=1 {alias}=2\n\
             M2 d2 g2 0 0 n1 W=10u L=1u NRD=1 NRS=1\n\
             M3 d2 g2 0 0 n1 W=10u L=1u NRD=1 NRS=1\n\
             .model n1 NMOS({card} RSH=10 SHMOD=1 RTH0=.01 CTH0=1.46e-5 CAPMOD=2)\n.end\n"
        );
        let net = Netlist::parse(&deck).unwrap();
        let op = engine.run_dc_op(&net).unwrap();
        let check = |a: Value, b: Value| {
            assert!((a - b).abs() < 1e-13 + 1e-6 * b.abs(), "{card}: {a} vs {b}");
        };
        check(
            op.branch_current_named("VD1").unwrap(),
            op.branch_current_named("VD2").unwrap(),
        );
        check(
            op.try_voltage_named("M1.__temp.internal").unwrap(),
            op.try_voltage_named("M2.__temp.internal").unwrap(),
        );
        let ac = &engine.run_ac(&net, &[1e6]).unwrap()[0];
        let current = |name: &str| {
            let i = ac
                .branch_names
                .iter()
                .position(|b| b.eq_ignore_ascii_case(name))
                .unwrap();
            ac.currents[i]
        };
        let tran = engine.run_tran(&net, 40e-12, 1e-12).unwrap();
        for (a, b) in [("VD1", "VD2"), ("VG1", "VG2")] {
            check(current(a).re, current(b).re);
            check(current(a).im, current(b).im);
            let left = tran.try_branch_current_waveform_named(a).unwrap();
            let right = tran.try_branch_current_waveform_named(b).unwrap();
            for (&x, &y) in left.iter().zip(right.iter()) {
                check(x, y);
            }
        }
        let invalid = deck.replace(&format!("{alias}=2"), &format!("{alias}=0"));
        let err = engine
            .run_dc_op(&Netlist::parse(&invalid).unwrap())
            .unwrap_err();
        assert!(err.to_string().contains("must be finite and > 0"), "{err}");
    }
}

/// Both references give a SOI device noise sources (ngspice `b3soi*noi.c`,
/// Xyce `N_DEV_MOSFET_B3SOI.C`) that the native ports do not implement, so
/// a noise analysis declines the device by name rather than reporting it as
/// silent. Every other small-signal analysis of the same deck runs.
fn assert_noise_declines_the_soi_device(netlist: &Netlist, label: &str) {
    let error = engine()
        .run_noise(netlist, 1, &[1.0e6], 300.15)
        .expect_err("SOI noise is not implemented and must not read as zero");
    match &error {
        rspice_core::SimulationError::UnsupportedCapability(refusal) => {
            assert_eq!(refusal.capability, "analysis.noise.device", "{label}");
            assert_eq!(
                refusal.instance.as_deref().map(str::to_ascii_lowercase),
                Some("m1".to_owned()),
                "{label}"
            );
        }
        other => panic!("{label}: expected a noise capability refusal, got {other}"),
    }
}

fn xyce_level10_default_gain_stage() -> &'static str {
    "* Xyce ACtests/bsim3soi/gain-stagesoi_default.cir\n\
     m1 3 2 0 0 nmos w=4u l=1u\n\
     rsource 1 2 100k\n\
     rload 3 vdd 25k\n\
     vdd1 vdd 0 5\n\
     vin 1 0 1.44 ac .1\n\
     .model nmos nmos level=10\n\
     .end\n"
}

fn b3soidd_n1_model_card() -> &'static str {
    include_str!("../../../../tests/ngspice/bsim3soidd/nmosdd.mod")
}

fn pd_n1_model_card() -> &'static str {
    include_str!("../../../../tests/ngspice/bsim3soipd/nmospd.mod")
}

fn pd_p1_model_card() -> &'static str {
    include_str!("../../../../tests/ngspice/bsim3soipd/pmospd.mod")
}

/// ngspice's FD card, at its LEVEL=55, which the Best dialect runs on EKV 2.6,
/// so the card carries the ngspice dialect with it.
fn fd_n1_model_card() -> &'static str {
    concat!(
        include_str!("../../../../tests/ngspice/bsim3soifd/nmosfd.mod"),
        "\n.options rspice_dialect=ngspice\n"
    )
}

fn xyce_bsim3soi_self_heating_model_card() -> &'static str {
    include_str!("../testdata/xyce_bsim3soi_nmos_3_2.mod")
}

fn xyce_bsim3soi_self_heating_model_card_with_cth(cth0: Value) -> String {
    let replacement = format!("cth0    = {cth0:.6e}");
    let updated = xyce_bsim3soi_self_heating_model_card().replace("cth0    = 1e-005", &replacement);
    assert_ne!(
        updated,
        xyce_bsim3soi_self_heating_model_card(),
        "expected test model to contain the default CTH0 token"
    );
    updated
}

fn level10_soimod3_auto_select_deck(selector_params: &str) -> String {
    format!(
        "\
        * Xyce/ngspice LEVEL=10 SOIMOD=3 auto-selects a native SOI family\n\
        m1 d g s 0 nmos w=4u l=1u\n\
        vd d 0 5\n\
        vg g 0 1.2\n\
        vs s 0 0\n\
        .model nmos nmos level=10 soimod=3 capmod=2 {selector_params}\n\
        .op\n\
        .end\n"
    )
}

#[test]
fn xyce_level10_soimod3_auto_selects_native_soi_family() {
    for (case, selector_params, expected_kind) in [
        ("pd", "", "B3SOIPD"),
        ("dd", "vbs0pd=-1 vbs0fd=0.5", "B3SOIDD"),
        ("fd", "vbs0fd=-1", "B3SOIFD"),
    ] {
        let deck = level10_soimod3_auto_select_deck(selector_params);
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let (_, report) = engine()
            .run_dc_op_with_report(&netlist)
            .unwrap_or_else(|err| panic!("SOIMOD=3 {case} auto-select deck must run: {err}"));
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
            .expect("m1 OP entry");

        assert_eq!(
            entry.device_kind, expected_kind,
            "SOIMOD=3 {case} selector should route to {expected_kind}"
        );
    }
}

#[test]
fn xyce_level10_soimod3_auto_selection_is_instance_length_aware() {
    let deck = "\
        * Xyce/ngspice SOIMOD=3 selector is per instance because Vbs0t depends on L\n\
        mshort d g 0 0 nmos w=4u l=0.2u\n\
        mlong d g 0 0 nmos w=4u l=5u\n\
        vd d 0 5\n\
        vg g 0 1.2\n\
        .model nmos nmos level=10 soimod=3 capmod=2 vbs0pd=-1 vbs0fd=0.5\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let (_, report) = engine()
        .run_dc_op_with_report(&netlist)
        .expect("SOIMOD=3 instance-length deck runs");
    let device_kind = |name: &str| {
        report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
            .map(|entry| entry.device_kind)
            .unwrap_or_else(|| panic!("missing OP entry for {name}"))
    };

    assert_eq!(device_kind("mshort"), "B3SOIPD");
    assert_eq!(device_kind("mlong"), "B3SOIDD");
}

/// ngspice defaults NRD, NRS and NRB to one square in every BSIMSOI
/// flavour — `b3soiddset.c:889,917,909`, `b3soifdset.c:890,918,910`,
/// `b3soipdset.c:1063,1093,1083`, `b4soiset.c:2115,2145,2135`, each
/// `if (!<x>Given) <x> = 1.0;` — so an instance that states none of them
/// still gets a square of sheet resistance on each terminal. B3SOIDD and
/// B3SOIFD defaulted all three to zero, which did not merely scale a
/// resistance to nothing: it removed the drain and source series resistors
/// from the circuit, and left `rbodyext = body_squares * rbsh` at an ideal
/// body contact. Only B3SOIPD agreed with the reference.
#[test]
fn every_soi_family_defaults_its_square_counts_to_one_square() {
    for (case, selector_params) in [
        ("pd", ""),
        ("dd", "vbs0pd=-1 vbs0fd=0.5"),
        ("fd", "vbs0fd=-1"),
    ] {
        let deck = format!(
            "\
        * A sheet resistance with no NRD/NRS still builds the terminal resistors\n\
        m1 d g s 0 nmos w=4u l=1u\n\
        vd d 0 5\n\
        vg g 0 1.2\n\
        vs s 0 0\n\
        .model nmos nmos level=10 soimod=3 capmod=2 rsh=10 {selector_params}\n\
        .op\n\
        .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let circuit = engine()
            .build_circuit(&netlist)
            .unwrap_or_else(|err| panic!("{case} circuit must build: {err}"));

        assert!(
            circuit.get_node_by_name("m1.__dint").is_some(),
            "{case}: a sheet resistance with no NRD must still give the drain its series resistor"
        );
        assert!(
            circuit.get_node_by_name("m1.__sint").is_some(),
            "{case}: a sheet resistance with no NRS must still give the source its series resistor"
        );
    }
}

/// A BSIMSOI instance that names no channel length or width opens at 5 um
/// in both references. ngspice assigns `l = w = 5e-6` in every SOI family
/// (b3soipdset.c:1086-1095, b3soiddset.c:910-919, b3soifdset.c:911-920),
/// and Xyce falls back to the model's L and W (N_DEV_MOSFET_B3SOI.C:3503-3507),
/// which default to 5 um themselves (3279-3284). The native ports opened at
/// zero, and their sizing pass then divided by a zero channel.
#[test]
fn every_soi_family_defaults_its_channel_geometry_to_five_microns() {
    for model_selector in [
        "level=55",
        "level=56",
        "level=57",
        "level=10 soimod=2",
        "level=10 soimod=1",
        "level=10 soimod=0",
    ] {
        let drain_current = |instance_geometry: &str, model_geometry: &str| {
            let deck = format!(
                "\
                * BSIMSOI channel geometry defaults\n\
                m1 d g 0 0 nmos {instance_geometry}\n\
                vd d 0 1\n\
                vg g 0 0.8\n\
                .model nmos nmos {model_selector} capmod=2 {model_geometry}\n\
                .op\n\
                .end\n"
            );
            let netlist = Netlist::parse(&deck).expect("geometry deck parses");
            soi_engine(model_selector)
                .run_dc_op(&netlist)
                .unwrap_or_else(|err| {
                    panic!(
                        "{model_selector} [{instance_geometry}|{model_geometry}] should run: {err}"
                    )
                })
                .branch_current_named("vd")
                .unwrap_or_else(|| panic!("missing VD branch for {model_selector}"))
        };
        assert_eq!(
            drain_current("", "").to_bits(),
            drain_current("w=5u l=5u", "").to_bits(),
            "{model_selector}: an instance without W or L must open at 5 um"
        );
        if model_selector.starts_with("level=10") {
            assert_eq!(
                drain_current("", "w=4u l=1u").to_bits(),
                drain_current("w=4u l=1u", "").to_bits(),
                "{model_selector}: Xyce takes the model's W and L for an instance without them"
            );
        }
    }
}

/// Xyce's `DEVICE VOLTLIM=0` drops the BSIMSOI gate seed and every per-iterate
/// limiter (N_DEV_MOSFET_B3SOI.C:8866, 8981, 9022). That changes the Newton
/// path and nothing else: each SOI family still solves a CMOS inverter, at the
/// operating point the limited solve reaches.
#[test]
fn every_soi_family_solves_with_voltage_limiting_disabled() {
    for model_selector in [
        "level=55",
        "level=56",
        "level=57",
        "level=10 soimod=2",
        "level=10 soimod=1",
        "level=10 soimod=0",
    ] {
        let deck = format!(
            "\
            * BSIMSOI inverter with and without voltage limiting\n\
            mn out in 0 0 nsoi w=4u l=0.15u\n\
            mp out in vdd vdd psoi w=10u l=0.15u\n\
            vdd vdd 0 2\n\
            vin in 0 0.6\n\
            .model nsoi nmos {model_selector}\n\
            .model psoi pmos {model_selector}\n\
            .op\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("inverter deck parses");
        let output = |device_voltage_limiting: bool| {
            Engine::new(
                SimulationConfig {
                    device_voltage_limiting,
                    ..SimulationConfig::default()
                }
                .with_spice_dialect(soi_dialect(model_selector)),
            )
            .run_dc_op(&netlist)
            .unwrap_or_else(|err| {
                panic!("{model_selector} with VOLTLIM={device_voltage_limiting} should run: {err}")
            })
            .try_voltage_named("out")
            .unwrap_or_else(|| panic!("missing V(out) for {model_selector}"))
        };
        let (limited, unlimited) = (output(true), output(false));
        assert!(
            (limited - unlimited).abs() <= 1.0e-6,
            "{model_selector}: V(out) {limited} limited, {unlimited} unlimited"
        );
    }
}

#[test]
fn xyce_level10_bsimsoi_rejects_unresolved_native_model_params() {
    let deck = xyce_level10_default_gain_stage().replace("level=10", "level=10 u0={missing_u0}");
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let message = engine()
        .run_dc_op(&netlist)
        .expect_err("native BSIMSOI must reject unresolved model parameters")
        .to_string();

    // Native model expressions resolve at construction; the common resolver
    // names the model, the parameter and the missing binding.
    assert!(
        message.contains("Model 'NMOS'")
            && message.contains("parameter 'U0'")
            && message.contains("could not be resolved")
            && message.contains("Undefined parameter: MISSING_U0"),
        "unresolved BSIMSOI model parameter should fail closed naming the binding: {message}"
    );
}

#[test]
fn native_b3soi_rejects_invalid_integer_model_selectors_without_defaulting() {
    for (level, selector, value) in [
        (55, "CAPMOD", "3.9"),
        (56, "CAPMOD", "3.9"),
        (57, "CAPMOD", "3.9"),
        (55, "CAPMOD", "4"),
        (56, "CAPMOD", "4"),
        (57, "CAPMOD", "4"),
        (55, "SHMOD", "0.9"),
        (56, "SHMOD", "0.9"),
        (57, "SHMOD", "0.9"),
        (55, "BINUNIT", "1.5"),
        (56, "BINUNIT", "1.5"),
        (57, "BINUNIT", "1.5"),
        (55, "PARAMCHK", "0.9"),
        (56, "PARAMCHK", "0.9"),
        (57, "PARAMCHK", "0.9"),
    ] {
        let deck = format!(
            "\
            * B3SOI invalid integer selector policy\n\
            m1 d g 0 0 nmos w=4u l=1u\n\
            vd d 0 1\n\
            vg g 0 0.8\n\
            .model nmos nmos level={level} {selector}={value}\n\
            .options rspice_dialect=ngspice\n\
            .op\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let message = match engine().run_dc_op_with_report(&netlist) {
            Ok(_) => panic!("LEVEL={level} {selector}={value} must not be accepted"),
            Err(error) => error.to_string(),
        };

        assert!(
            message.contains("B3SOI") && message.contains(selector),
            "error should identify the invalid native B3SOI selector LEVEL={level} {selector}={value}: {message}"
        );
        assert!(
            message.contains("finite integer"),
            "error should explain native B3SOI selectors must be finite integers: {message}"
        );
    }
}

#[test]
fn xyce_level10_bsimsoi_rejects_invalid_non_mobmod_model_selectors_without_defaulting() {
    for (soimod, expected_family) in [(0, "B3SOIPD"), (1, "B3SOIDD"), (2, "B3SOIFD")] {
        let deck = format!(
            "\
            * Xyce LEVEL=10 invalid integer selector policy\n\
            m1 d g 0 0 nmos w=4u l=1u\n\
            vd d 0 1\n\
            vg g 0 0.8\n\
            .model nmos nmos level=10 soimod={soimod} capmod=3.9\n\
            .op\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let message = match engine().run_dc_op_with_report(&netlist) {
            Ok(_) => panic!("LEVEL=10 SOIMOD={soimod} CAPMOD=3.9 must not be accepted"),
            Err(error) => error.to_string(),
        };

        assert!(
            message.contains(expected_family) && message.contains("CAPMOD"),
            "error should identify the invalid Xyce LEVEL=10 native {expected_family} selector: {message}"
        );
        assert!(
            message.contains("finite integer"),
            "error should explain native BSIMSOI selectors must be finite integers: {message}"
        );
    }
}

#[test]
fn b3soi_mobmod_uses_ngspice_integer_selector_coercion() {
    for (model_selector, expected_family) in [
        ("level=55", "B3SOIFD"),
        ("level=56", "B3SOIDD"),
        ("level=57", "B3SOIPD"),
        ("level=10 soimod=2", "B3SOIFD"),
        ("level=10 soimod=1", "B3SOIDD"),
        ("level=10 soimod=0", "B3SOIPD"),
    ] {
        for (raw_mobmod, coerced_mobmod) in [("1.9", "2"), ("-0.5", "0")] {
            let deck = |mobmod: &str| {
                format!(
                    "\
                    * ngspice coerces B3SOI MOBMOD with floor(raw + 0.5)\n\
                    m1 d g 0 0 nmos w=4u l=1u\n\
                    vd d 0 1\n\
                    vg g 0 0.8\n\
                    .model nmos nmos {model_selector} mobmod={mobmod} capmod=2\n\
                    .op\n\
                    .end\n"
                )
            };
            let coerced_netlist =
                Netlist::parse(&deck(coerced_mobmod)).expect("coerced MOBMOD deck parses");
            let raw_netlist = Netlist::parse(&deck(raw_mobmod)).expect("raw MOBMOD deck parses");

            let (coerced, coerced_report) = soi_engine(model_selector)
                .run_dc_op_with_report(&coerced_netlist)
                .unwrap_or_else(|err| {
                    panic!("{model_selector} MOBMOD={coerced_mobmod} should run: {err}")
                });
            let (raw, raw_report) = soi_engine(model_selector)
                .run_dc_op_with_report(&raw_netlist)
                .unwrap_or_else(|err| {
                    panic!(
                        "{model_selector} MOBMOD={raw_mobmod} should coerce to MOBMOD={coerced_mobmod}: {err}"
                    )
                });

            let raw_entry = raw_report
                .entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
                .expect("raw MOBMOD OP entry");
            let coerced_entry = coerced_report
                .entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
                .expect("coerced MOBMOD OP entry");

            assert_eq!(
                raw_entry.device_kind, expected_family,
                "{model_selector} MOBMOD={raw_mobmod} should route to {expected_family}"
            );
            assert_eq!(
                coerced_entry.device_kind, expected_family,
                "{model_selector} MOBMOD={coerced_mobmod} should route to {expected_family}"
            );
            assert_rel(
                &format!("{model_selector} MOBMOD={raw_mobmod} aliases to {coerced_mobmod} I(VD)"),
                raw.branch_current_named("vd")
                    .unwrap_or_else(|| panic!("missing raw VD branch for {model_selector}")),
                coerced
                    .branch_current_named("vd")
                    .unwrap_or_else(|| panic!("missing coerced VD branch for {model_selector}")),
                1.0e-12,
            );
        }
    }
}

#[test]
fn native_b3soi_rejects_invalid_debug_instance_selector_without_rounding() {
    for (level, debug_value, expected_family) in [
        (55, "-0.6", "B3SOIFD"),
        (56, "-0.6", "B3SOIDD"),
        (57, "-0.6", "B3SOIPD"),
        (57, "-2", "B3SOIPD"),
        (56, "2147483648", "B3SOIDD"),
        (55, "1e309", "B3SOIFD"),
    ] {
        let deck = format!(
            "\
            * B3SOI invalid DEBUG instance selector policy\n\
            m1 d g 0 0 nmos w=4u l=1u debug={debug_value}\n\
            vd d 0 1\n\
            vg g 0 0.8\n\
            .model nmos nmos level={level} capmod=2\n\
            .options rspice_dialect=ngspice\n\
            .op\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let message = match engine().run_dc_op_with_report(&netlist) {
            Ok(_) => panic!("LEVEL={level} DEBUG={debug_value} must not be accepted"),
            Err(error) => error.to_string(),
        };

        assert!(
            message.contains(expected_family) && message.contains("DEBUG"),
            "error should identify the invalid native {expected_family} DEBUG={debug_value}: {message}"
        );
        assert!(
            message.contains("finite integer"),
            "error should explain native B3SOI DEBUG must be a finite integer: {message}"
        );
    }
}

#[test]
fn native_b3soi_accepts_ngspice_debug_diagnostic_instances() {
    for (level, debug_value, expected_family) in [
        (55, "1", "B3SOIFD"),
        (56, "1", "B3SOIDD"),
        (57, "1", "B3SOIPD"),
        (55, "2147483647", "B3SOIFD"),
        (56, "2147483647", "B3SOIDD"),
        (57, "2147483647", "B3SOIPD"),
    ] {
        let deck = format!(
            "\
            * B3SOI DEBUG=1 is an ngspice-compatible diagnostic mode\n\
            m1 d g 0 0 nmos w=4u l=1u debug={debug_value}\n\
            vd d 0 1\n\
            vg g 0 0.8\n\
            .model nmos nmos level={level} capmod=2\n\
            .options rspice_dialect=ngspice\n\
            .op\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");

        engine()
            .run_dc_op_with_report(&netlist)
            .unwrap_or_else(|error| {
                panic!(
                    "LEVEL={level} {expected_family} DEBUG={debug_value} should be accepted: {error}"
                )
            });
    }
}

#[test]
fn native_b3soi_debug_diagnostics_do_not_suppress_dynamic_charge_requirements() {
    for (level, expected_family) in [(55, "B3SOIFD"), (56, "B3SOIDD"), (57, "B3SOIPD")] {
        let deck = format!(
            "\
            * DEBUG=1 is diagnostic only; it must not suppress charge-analysis support checks\n\
            m1 out in 0 0 nmos w=4u l=1u debug=1\n\
            rload out vdd 25k\n\
            vdd vdd 0 5\n\
            vin in 0 1.2 ac 1\n\
            .model nmos nmos level={level} capmod=0\n\
            .options rspice_dialect=ngspice\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let message = engine()
            .run_ac(&netlist, &[1.0e6])
            .expect_err("DEBUG=1 must not bypass unsupported dynamic charge checks")
            .to_string();

        assert!(
            message.contains(expected_family) && message.contains("CAPMOD=0"),
            "DEBUG=1 dynamic-charge error should identify native {expected_family} CAPMOD=0: {message}"
        );
    }
}

#[test]
fn xyce_level10_bsimsoi_rejects_invalid_debug_instance_selector_without_rounding() {
    for (soimod, expected_family) in [(0, "B3SOIPD"), (1, "B3SOIDD"), (2, "B3SOIFD")] {
        let deck = format!(
            "\
            * Xyce LEVEL=10 invalid DEBUG instance selector policy\n\
            m1 d g 0 0 nmos w=4u l=1u debug=0.6\n\
            vd d 0 1\n\
            vg g 0 0.8\n\
            .model nmos nmos level=10 soimod={soimod} capmod=2\n\
            .op\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let message = match engine().run_dc_op_with_report(&netlist) {
            Ok(_) => panic!("LEVEL=10 SOIMOD={soimod} DEBUG=0.6 must not be accepted"),
            Err(error) => error.to_string(),
        };

        assert!(
            message.contains(expected_family) && message.contains("DEBUG"),
            "error should identify the invalid Xyce LEVEL=10 native {expected_family} DEBUG selector: {message}"
        );
        assert!(
            message.contains("finite integer"),
            "error should explain native B3SOI DEBUG must be a finite integer: {message}"
        );
    }
}

#[test]
fn parameterized_b3soi_debug_selector_is_validated_after_flattening() {
    let deck = "\
        * Subcircuit DEBUG parameter must not bypass native B3SOI selector validation\n\
        .subckt soi_cell d g s e dbg=0\n\
        m1 d g s e nmos w=4u l=1u debug={dbg}\n\
        .ends soi_cell\n\
        x1 d g 0 0 soi_cell dbg=0.6\n\
        vd d 0 1\n\
        vg g 0 0.8\n\
        .model nmos nmos level=55 capmod=2\n\
        .options rspice_dialect=ngspice\n\
        .op\n\
        .end\n";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let message = match engine().run_dc_op_with_report(&netlist) {
        Ok(_) => panic!("flattened DEBUG=0.6 must not be accepted"),
        Err(error) => error.to_string(),
    };

    assert!(
        message.contains("B3SOIFD") && message.contains("DEBUG"),
        "error should identify the invalid flattened B3SOIFD DEBUG selector: {message}"
    );
    assert!(
        message.contains("finite integer"),
        "error should explain flattened native B3SOI DEBUG must be a finite integer: {message}"
    );
}

#[test]
fn xyce_level10_rsh_default_squares_matches_xyce710_ngspice46_dc_op() {
    let deck = "\
        * native SOI RSH defaults NRD/NRS to one square\n\
        m1 d g s 0 nmos w=4u l=1u\n\
        vd d 0 5\n\
        vg g 0 1.2\n\
        vs s 0 0\n\
        .model nmos nmos level=10 soimod=0 rsh=10 capmod=2\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let (op, report) = engine()
        .run_dc_op_with_report(&netlist)
        .expect("RSH operating point runs");

    let voltage = |name: &str| {
        op.try_voltage_named(name)
            .unwrap_or_else(|| panic!("missing node {name}"))
    };
    let branch = |name: &str| {
        op.branch_current_named(name)
            .unwrap_or_else(|| panic!("missing branch {name}"))
    };

    // Xyce 7.10 LEVEL=10 and ngspice-46 LEVEL=57 agree on this PD/RSH DC
    // point. The omitted NRD/NRS instance parameters default to one square in
    // both engines, so the 10 ohm sheet resistance creates visible prime-node
    // drops of about 45.7 uV on each terminal.
    assert_rel("I(VD)", branch("vd"), -4.56969270e-6, 2.0e-5);
    assert_rel("I(VS)", branch("vs"), 4.56969270e-6, 2.0e-5);
    assert_rel("V(M1.__dint)", voltage("M1.__dint"), 4.999954303073, 2.0e-8);
    assert_rel("V(M1.__sint)", voltage("M1.__sint"), 4.56969270e-5, 2.0e-5);

    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("m1 OP entry");
    assert_eq!(entry.device_kind, "B3SOIPD");
    assert_eq!(entry.region, Some("saturation"));
    let param = |name: &str| {
        entry
            .params
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
            .unwrap_or_else(|| panic!("missing OP param {name}"))
    };
    assert_rel("id", param("id"), 4.56969e-6, 2.0e-5);
    assert_rel("vgs", param("vgs"), 1.19995, 2.0e-5);
    assert_rel("vds", param("vds"), 4.99991, 2.0e-5);
    assert_rel("vbs", param("vbs"), 3.56303e-2, 2.0e-5);
    assert_rel("gm", param("gm"), 5.87320e-5, 2.0e-5);
    assert_rel("gds", param("gds"), 2.83329e-7, 2.0e-5);
    assert_rel("gmb", param("gmb"), 2.79859e-5, 2.0e-5);
    assert_rel("vth", param("vth"), 1.08731, 2.0e-5);
    assert_rel("vdsat", param("vdsat"), 9.72944e-2, 2.0e-5);
}

#[test]
fn xyce_level10_capmod3_rsh_dc_op_matches_xyce710_ngspice46_dc_path() {
    let deck = "\
        * Xyce BSIMSOI3 dcSweep-style CAPMOD=3 remains valid for DC\n\
        m1 d g s 0 nmos w=4u l=1u\n\
        vd d 0 5\n\
        vg g 0 1.2\n\
        vs s 0 0\n\
        .model nmos nmos level=10 soimod=0 rsh=10 capmod=3\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = engine().run_dc_op(&netlist).expect("CAPMOD=3 DC OP runs");

    assert_rel(
        "I(VD)",
        op.branch_current_named("vd").expect("VD branch current"),
        -4.56969270e-6,
        2.0e-5,
    );
    assert_rel(
        "V(M1.__dint)",
        op.try_voltage_named("M1.__dint")
            .expect("internal drain prime"),
        4.999954303073,
        2.0e-8,
    );
}

#[test]
fn xyce_level10_capmod3_rsh_dc_sweep_uses_native_pd_dc_path() {
    let deck = "\
        * Xyce BSIMSOI3 dcSweep-style CAPMOD=3 remains valid for DC sweep\n\
        m1 d g s 0 nmos w=4u l=1u\n\
        vd d 0 5\n\
        vg g 0 0\n\
        vs s 0 0\n\
        .model nmos nmos level=10 soimod=0 rsh=10 capmod=3\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let results = engine()
        .run_dc_sweep(&netlist, "vg", 0.8, 1.2, 0.2)
        .expect("CAPMOD=3 DC sweep runs");

    assert_eq!(results.len(), 3);
    let (_, final_point) = results
        .iter()
        .find(|(sweep, _)| (sweep - 1.2).abs() < 1.0e-12)
        .expect("VG=1.2 point present");
    assert_rel(
        "I(VD) at VG=1.2",
        final_point
            .branch_current_named("vd")
            .expect("VD branch current"),
        -4.56969270e-6,
        2.0e-5,
    );
    assert_rel(
        "V(M1.__dint) at VG=1.2",
        final_point
            .try_voltage_named("M1.__dint")
            .expect("internal drain prime"),
        4.999954303073,
        2.0e-8,
    );
}

#[test]
fn xyce_level10_capmod3_pd_ac_matches_ngspice46_level57_oracle() {
    let deck = "\
        * Xyce LEVEL=10 SOIMOD=0 CAPMOD=3 routes to native PD charge model\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        rload out vdd 25k\n\
        vdd vdd 0 5\n\
        vin in 0 1.2 ac 1\n\
        .model nmos nmos level=10 soimod=0 capmod=3\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let ngspice_reference: [(f64, f64, f64); 4] = [
        (1.0e6, -1.71490204316328, 1.113655509533947e-3),
        (1.0e7, -1.71488061804644, 1.113652229046714e-2),
        (1.0e8, -1.71273891507125, 1.113236042102483e-1),
        (1.0e9, -1.50636142781689, 1.073130836579288),
    ];
    let freqs = ngspice_reference
        .iter()
        .map(|(freq, _, _)| *freq)
        .collect::<Vec<_>>();
    let results = engine()
        .run_ac(&netlist, &freqs)
        .expect("PD CAPMOD=3 AC runs natively");

    for (result, (freq, re_ref, im_ref)) in results.iter().zip(ngspice_reference) {
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("node out in AC result");
        let v = result.voltages[idx];
        let reference_mag = re_ref.hypot(im_ref).max(1.0e-12);
        let rel = (v.re - re_ref).hypot(v.im - im_ref) / reference_mag;
        assert!(
            rel < 5.0e-5,
            "PD CAPMOD=3 AC mismatch at {freq:.3e} Hz: rspice=({:.9e},{:.9e}) ngspice=({re_ref:.9e},{im_ref:.9e}) rel={rel:.3e}",
            v.re,
            v.im
        );
    }
}

#[test]
fn xyce_level10_capmod3_pd_transient_matches_ngspice46_level57_oracle() {
    let deck = "\
        * Xyce LEVEL=10 SOIMOD=0 CAPMOD=3 routes to native PD transient charges\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        rload out vdd 25k\n\
        vdd vdd 0 5\n\
        vin in 0 pulse(0 1.2 0 50p 50p 1.0n 2.0n)\n\
        .model nmos nmos level=10 soimod=0 capmod=3\n\
        .tran 0.05n 4n\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = engine()
        .run_tran(&netlist, 4.0e-9, 0.05e-9)
        .expect("PD CAPMOD=3 transient runs natively");
    let out = transient_node_series(&result.node_names, &result.voltages, "out");

    // ngspice-46 LEVEL=57 CAPMOD=3 oracle from the same deck, `tran 0.05n 4n`
    // followed by `linearize v(out)`.
    let reference = [
        (0.20e-9, 3.893267591199596),
        (1.00e-9, 3.905511537365071),
        (1.20e-9, 4.937371670965534),
        (2.50e-9, 3.915015700243554),
        (3.20e-9, 4.938431276907882),
        (4.00e-9, 4.999999874999889),
    ];
    for (time, expected) in reference {
        let got = interpolate(&result.time, out, time);
        assert_rel(&format!("V(out) at {time:.3e}s"), got, expected, 2.0e-2);
    }
}

#[test]
fn xyce_level10_capmod3_pd_other_charge_analyses_run_natively() {
    let deck = "\
        * CAPMOD=3 PD charge model should be available to all small-signal charge analyses\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        rload out vdd 25k\n\
        vdd vdd 0 5\n\
        vin in 0 1.2 ac 1\n\
        .model nmos nmos level=10 soimod=0 capmod=3\n\
        .end\n";
    let netlist = Netlist::parse(deck).expect("deck parses");

    assert_noise_declines_the_soi_device(&netlist, "PD CAPMOD=3");

    let pz_engine = engine();
    let pz_circuit = pz_engine
        .build_circuit(&netlist)
        .expect("PD CAPMOD=3 PZ circuit builds");
    let input = pz_circuit.get_node_by_name("in").expect("input node");
    let output = pz_circuit.get_node_by_name("out").expect("output node");
    let pz = pz_engine
        .run_pz_ports(&netlist, input, None, output, None, false, true, false)
        .expect("pole extraction should use native PD CAPMOD=3 charge model");
    assert!(
        !pz.poles.is_empty(),
        "PD CAPMOD=3 must expose dynamic poles"
    );

    let stb_deck = "\
        * STB also uses the PD small-signal charge path\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        vdd out 0 5\n\
        vin in 0 1.2\n\
        vprobe out sense 0\n\
        rload sense 0 1k\n\
        .model nmos nmos level=10 soimod=0 capmod=3\n\
        .end\n";
    let stb_netlist = Netlist::parse(stb_deck).expect("STB deck parses");
    engine()
        .run_stb(
            &stb_netlist,
            StbConfig::new()
                .with_sweep(1.0e3, 1.0e6, 3)
                .with_probe("vprobe"),
        )
        .expect("STB should use native PD CAPMOD=3 charge model");
}

#[test]
fn zero_hz_transfer_function_does_not_require_dynamic_charge_support() {
    let deck = "\
        * .TF is a 0 Hz small-signal solve, so FD CAPMOD=2 charges are not needed\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        rload out vdd 25k\n\
        vdd vdd 0 5\n\
        vin in 0 1.2\n\
        .model nmos nmos level=55 capmod=2\n\
        .options rspice_dialect=ngspice\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = engine()
        .run_transfer_function_with_abort(&netlist, "out", None, false, "vin", &NoAbort)
        .expect(".TF should not require a dynamic charge model at 0 Hz");

    assert!(
        result.gain.is_finite(),
        ".TF gain should be a finite DC small-signal value"
    );
}

#[test]
fn debug_minus_one_suppresses_unsupported_b3soi_dynamic_charges_in_ac() {
    for (level, capmod) in [(55, 0), (56, 0), (57, 0)] {
        let deck = format!(
            "\
            * DEBUG=-1 runs the SOI device quasi-statically without dynamic charge stamps\n\
            m1 out in 0 0 nmos w=4u l=1u debug=-1\n\
            rload out vdd 25k\n\
            vdd vdd 0 5\n\
            vin in 0 1.2 ac 1\n\
            .model nmos nmos level={level} capmod={capmod}\n\
            .options rspice_dialect=ngspice\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        engine().run_ac(&netlist, &[1.0e6]).unwrap_or_else(|err| {
            panic!("LEVEL={level} CAPMOD={capmod} DEBUG=-1 AC should suppress charges: {err}")
        });
    }
}

#[test]
fn native_soi_dd_capmod2_charge_analyses_run_natively() {
    let deck = "\
        * DD CAPMOD=2 has native charge equations\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        vdd out 0 5\n\
        vin in 0 1.2 ac 1\n\
        .model nmos nmos level=56 capmod=2\n\
        .end\n";
    let netlist = Netlist::parse(deck).expect("deck parses");
    engine()
        .run_dc_op(&netlist)
        .unwrap_or_else(|err| panic!("B3SOIDD CAPMOD=2 DC should run: {err}"));

    engine()
        .run_ac(&netlist, &[1.0e6])
        .expect("DD CAPMOD=2 AC should run");
    engine()
        .run_tran(&netlist, 1.0e-9, 0.1e-9)
        .expect("DD CAPMOD=2 transient should run");
    assert_noise_declines_the_soi_device(&netlist, "DD CAPMOD=2");
    let pz_engine = engine();
    let pz_circuit = pz_engine
        .build_circuit(&netlist)
        .expect("DD CAPMOD=2 PZ circuit builds");
    let input = pz_circuit.get_node_by_name("in").expect("input node");
    let output = pz_circuit.get_node_by_name("out").expect("output node");
    let pz = pz_engine
        .run_pz_ports(&netlist, input, None, output, None, false, true, false)
        .expect("DD CAPMOD=2 pole extraction should run");
    assert!(
        !pz.poles.is_empty(),
        "DD CAPMOD=2 must expose dynamic poles"
    );

    let stb_deck = "\
        * STB shares the DD small-signal charge gate\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        vdd out 0 5\n\
        vin in 0 1.2\n\
        vprobe out sense 0\n\
        rload sense 0 1k\n\
        .model nmos nmos level=56 capmod=2\n\
        .end\n";
    let stb_netlist = Netlist::parse(stb_deck).expect("STB deck parses");
    engine()
        .run_stb(
            &stb_netlist,
            StbConfig::new()
                .with_sweep(1.0e3, 1.0e6, 3)
                .with_probe("vprobe"),
        )
        .expect("DD CAPMOD=2 STB should run");
}

#[test]
fn native_soi_fd_capmod2_charge_analyses_run_natively() {
    let deck = "\
        * FD CAPMOD=2 has native charge equations\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        rload out vdd 25k\n\
        vdd vdd 0 5\n\
        vin in 0 1.2 ac 1\n\
        .model nmos nmos level=55 capmod=2\n\
        .options rspice_dialect=ngspice\n\
        .end\n";
    let netlist = Netlist::parse(deck).expect("deck parses");
    engine()
        .run_dc_op(&netlist)
        .expect("FD CAPMOD=2 DC should run");
    engine()
        .run_ac(&netlist, &[1.0e6])
        .expect("FD CAPMOD=2 AC should run");
    engine()
        .run_tran(&netlist, 1.0e-9, 0.1e-9)
        .expect("FD CAPMOD=2 transient should run");
    assert_noise_declines_the_soi_device(&netlist, "FD CAPMOD=2");
    let pz_engine = engine().resolved_for_netlist(&netlist);
    let pz_circuit = pz_engine
        .build_circuit(&netlist)
        .expect("FD CAPMOD=2 PZ circuit builds");
    let input = pz_circuit.get_node_by_name("in").expect("input node");
    let output = pz_circuit.get_node_by_name("out").expect("output node");
    let pz = pz_engine
        .run_pz_ports(&netlist, input, None, output, None, false, true, false)
        .expect("FD CAPMOD=2 pole extraction should run");
    assert!(
        !pz.poles.is_empty(),
        "FD CAPMOD=2 must expose dynamic poles"
    );

    let stb_deck = "\
        * STB shares the FD small-signal charge path\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        vdd out 0 5\n\
        vin in 0 1.2\n\
        vprobe out sense 0\n\
        rload sense 0 1k\n\
        .model nmos nmos level=55 capmod=2\n\
        .options rspice_dialect=ngspice\n\
        .end\n";
    let stb_netlist = Netlist::parse(stb_deck).expect("STB deck parses");
    engine()
        .run_stb(
            &stb_netlist,
            StbConfig::new()
                .with_sweep(1.0e3, 1.0e6, 3)
                .with_probe("vprobe"),
        )
        .expect("FD CAPMOD=2 STB should run");
}

#[test]
fn native_soi_fd_capmod2_ac_matches_ngspice46_level55_oracle() {
    let deck = "\
        * Native B3SOIFD CAPMOD=2 should use its own charge equations\n\
        m1 out in 0 0 nmos w=4u l=1u\n\
        rload out vdd 25k\n\
        vdd vdd 0 5\n\
        vin in 0 1.2 ac 1\n\
        .model nmos nmos level=55 capmod=2\n\
        .options rspice_dialect=ngspice\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let ngspice_reference: [(f64, f64, f64); 4] = [
        (1.0e6, -9.66674e-2, 2.709996e-4),
        (1.0e7, -9.66625e-2, 2.709987e-3),
        (1.0e8, -9.61760e-2, 2.709105e-2),
        (1.0e9, -4.90758e-2, 2.623668e-1),
    ];
    let freqs = ngspice_reference
        .iter()
        .map(|(freq, _, _)| *freq)
        .collect::<Vec<_>>();
    let results = engine()
        .run_ac(&netlist, &freqs)
        .expect("FD CAPMOD=2 AC runs natively");

    for (result, (freq, re_ref, im_ref)) in results.iter().zip(ngspice_reference) {
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("node out in AC result");
        let v = result.voltages[idx];
        let reference_mag = re_ref.hypot(im_ref).max(1.0e-12);
        let rel = (v.re - re_ref).hypot(v.im - im_ref) / reference_mag;
        assert!(
            rel < 5.0e-5,
            "FD CAPMOD=2 AC mismatch at {freq:.3e} Hz: rspice=({:.9e},{:.9e}) ngspice=({re_ref:.9e},{im_ref:.9e}) rel={rel:.3e}",
            v.re,
            v.im
        );
    }
}

/// Trapezoid integral of a sampled current over `[from, to]`, with the window
/// ends interpolated: the charge it moved there.
fn charge_moved(time: &[Value], current: &[Value], from: Value, to: Value) -> Value {
    let mut prev = (from, interpolate(time, current, from));
    let mut sum = 0.0;
    for (&t, &i) in time.iter().zip(current) {
        if t > from && t < to {
            sum += 0.5 * (t - prev.0) * (i + prev.1);
            prev = (t, i);
        }
    }
    sum + 0.5 * (to - prev.0) * (interpolate(time, current, to) + prev.1)
}

/// The charge each window of `windows` moved through each named source. With
/// `held_ends`, each window starts and ends on a held bias with the ramp
/// between, and the conduction current, linear in a small ramp, is taken out
/// as the trapezoid of its end values.
fn fd_charges_moved(
    deck: &str,
    tstop: Value,
    step: Value,
    sources: &[&str],
    windows: &[(Value, Value)],
    held_ends: bool,
) -> Vec<Vec<Value>> {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = engine()
        .run_tran(&netlist, tstop, step)
        .expect("FD ramp runs");
    sources
        .iter()
        .map(|name| {
            let branch = result
                .branch_names
                .iter()
                .position(|branch| branch.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("missing branch {name} in {:?}", result.branch_names));
            let current = &result.branch_currents[branch];
            windows
                .iter()
                .map(|&(from, to)| {
                    let conduction = if held_ends {
                        0.5 * (to - from)
                            * (interpolate(&result.time, current, from)
                                + interpolate(&result.time, current, to))
                    } else {
                        0.0
                    };
                    charge_moved(&result.time, current, from, to) - conduction
                })
                .collect()
        })
        .collect()
}

#[test]
fn level10_ideal_fd_uses_bsimsoi3_channel_and_conserves_charge() {
    // Xyce 7.10, forced and auto-selected ideal FD. A gate drive moves
    // CGEO * L through E (0.314159 µA at 1 GHz), with no buried-body Qe1.
    for (selection, id, id_im) in [
        ("SOIMOD=2 CAPMOD=2", 1.2876405422e-3, 66.95080474e-6),
        (
            "SOIMOD=3 VBS0FD=-1 CAPMOD=3 K1B=.5 MOINFD=2",
            1.3572156122e-3,
            61.73485165e-6,
        ),
    ] {
        let deck = |gate: &str| {
            format!(
                "FD back gate\nVD d 0 .15\nVG g 0 {gate}\nVS s 0 .9\nVE e 0 -.1\n\
             M1 d g s e n W=10u L=.25u\n.model n NMOS(LEVEL=10 {selection} \
             TBOX=80n TSI=50n TOX=4.5n VTH0=.4 CGEO=2e-10)\n.end\n"
            )
        };
        let net = Netlist::parse(&deck("DC 1.2 AC 1")).unwrap();
        let id_at = |vg: &str| {
            engine()
                .run_dc_op(&Netlist::parse(&deck(vg)).unwrap())
                .unwrap()
                .branch_current_named("VD")
                .unwrap()
        };
        let drain = id_at("1.2");
        assert!((drain - id).abs() < 1e-10, "{selection} I(VD)={drain:e}");
        // Sources in deck order: VD, VG, VS, VE. Xyce floors the
        // derivative at the absent body contact. The default follows
        // the actual current and charge slopes.
        let xyce = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let drain = xyce.run_ac(&net, &[1e9]).unwrap()[0].currents[0].im;
        assert!(
            (drain - id_im).abs() < 1e-10,
            "{selection} Xyce Im I(VD)={drain:e}"
        );
        let ac = &engine().run_ac(&net, &[1e9]).unwrap()[0];
        let gm = (id_at("1.20001") - id_at("1.19999")) / 2e-5;
        assert!(
            (ac.currents[0].re - gm).abs() < 1e-9,
            "{selection} gm={gm:e}"
        );
        let overlap = 2e-10 * 0.25e-6;
        let omega = std::f64::consts::TAU * 1e9;
        assert!((ac.currents[3].im - omega * overlap).abs() < 1e-14);
        assert!(ac.currents.iter().map(|i| i.im).sum::<f64>().abs() < 1e-14);
        let moved = fd_charges_moved(
            &deck("PWL(0 1.195 1p 1.195 3p 1.205)"),
            4e-12,
            0.01e-12,
            &["ve", "vg"],
            &[(1.25e-12, 2.75e-12)],
            false,
        );
        assert!((moved[0][0] - 0.0075 * overlap).abs() < 1e-21, "{moved:?}");
        let gate = ac.currents[1].im / omega * 0.0075;
        assert!(
            (moved[1][0] - gate).abs() < 0.005 * gate.abs(),
            "{moved:?} vs {gate:e}"
        );
    }
}

/// ngspice-46 B3SOIFD runs one charge block for CAPMOD 2 and 3; CAPMOD 3 only
/// re-derives the back-gate charge's drain voltage from the IV Vdsat. Along a
/// gate ramp at VE = 0.5 V the charge each 0.3 V window moves through the gate
/// and the back gate is ngspice-46's (`tran 0.01p 16p 0 0.01p`, `method=trap`,
/// `meas integ`; the same windows at 0.002 ps agree to 7e-5). The CAPMOD 2 card
/// moves 1.835e-16, 9.85e-17 and 9.65e-17 C through the back gate in the last
/// three windows.
#[test]
fn native_soi_fd_capmod3_charges_match_ngspice46_along_a_gate_ramp() {
    let deck = format!(
        "* B3SOIFD CAPMOD 3 gate ramp\n\
         vd d 0 1.5\n\
         vg g 0 pwl(0 0 1p 0 2p 0.1 5p 0.4 8p 0.7 11p 1.0 14p 1.3 16p 1.5)\n\
         vs s 0 0\n\
         ve e 0 0.5\n\
         m1 d g s e n1 w=10u l=0.25u\n\
         .option gmin=1e-25\n\
         {}\n\
         .end\n",
        fd_n1_model_card()
    );
    let windows = [
        (2.0e-12, 5.0e-12),
        (5.0e-12, 8.0e-12),
        (8.0e-12, 11.0e-12),
        (11.0e-12, 14.0e-12),
    ];
    let ngspice: [(&str, [Value; 4]); 2] = [
        (
            "vg",
            [-6.741358e-16, -4.714372e-15, -5.695596e-15, -5.647780e-15],
        ),
        (
            "ve",
            [8.473586e-16, 2.028175e-16, 1.250468e-16, 1.249793e-16],
        ),
    ];
    let moved = fd_charges_moved(&deck, 16.0e-12, 0.01e-12, &["vg", "ve"], &windows, false);
    for ((source, expected), got) in ngspice.iter().zip(&moved) {
        for (k, (&want, &q)) in expected.iter().zip(got).enumerate() {
            let rel = (q - want).abs() / want.abs();
            assert!(
                rel < 1.0e-3,
                "{source} window {k}: rspice {q:.6e} C vs ngspice {want:.6e} C (rel {rel:.2e})"
            );
        }
    }
}

/// ngspice-46's FD capacitances are not all the derivatives of its charges. It
/// chains dVdseffCV/dVb through a VdsatCV that already carries its +1e-5 offset,
/// a 10% error where Vgsteff ~ 1e-4. In forward subthreshold (VD = 1.5 V,
/// VG = VS = VE = 0) a 2 mV back-gate ramp moves 1.25967e-20, -1.23327e-20 and
/// -2.640e-22 C/V through the gate, drain and source in ngspice-46
/// (`tran 0.005p 2p 0 0.005p`, `method=trap`, `meas integ`; Gear-1 agrees to
/// 7e-6), while its 1 MHz back-gate capacitances there are 1.14843e-20,
/// -1.14700e-20 and -1.4395e-23 F. RSpice keeps those charges and stamps their
/// derivatives, so its AC capacitances are its own charge differences.
#[test]
fn native_soi_fd_back_gate_capacitance_is_the_derivative_of_its_charge() {
    let deck = |ve: &str| {
        format!(
            "* B3SOIFD forward subthreshold, back gate driven\n\
             vd d 0 1.5\n\
             vg g 0 0\n\
             vs s 0 0\n\
             ve e 0 {ve}\n\
             m1 d g s e n1 w=10u l=0.25u\n\
             .option gmin=1e-25\n\
             {}\n\
             .end\n",
            fd_n1_model_card()
        )
    };
    let sources = ["vg", "vd", "vs"];
    let ramp = 2.0e-3;
    let moved = fd_charges_moved(
        &deck("pwl(0 -1m 0.5p -1m 1.5p 1m)"),
        2.0e-12,
        0.005e-12,
        &sources,
        &[(0.0, 2.0e-12)],
        true,
    );
    let freq = 1.0e6;
    let omega = 2.0 * std::f64::consts::PI * freq;
    let netlist = Netlist::parse(&deck("dc 0 ac 1")).expect("AC deck parses");
    let ac = engine().run_ac(&netlist, &[freq]).expect("FD AC runs");
    let ngspice_charge = [1.2596715e-20, -1.23326905e-20, -2.64004e-22];
    let ngspice_ac = [
        7.21581641769e-14 / omega,
        -7.206771919635e-14 / omega,
        -9.044497846428e-17 / omega,
    ];
    let scale = ngspice_charge[0];
    assert!(
        (ngspice_ac[0] - ngspice_charge[0]).abs() > 0.05 * scale,
        "the ngspice-46 evidence: its gate capacitance is not its charge derivative"
    );
    for (k, name) in sources.iter().enumerate() {
        let branch = ac[0]
            .branch_names
            .iter()
            .position(|branch| branch.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("missing branch {name} in {:?}", ac[0].branch_names));
        let capacitance = -ac[0].currents[branch].im / omega;
        let charge_slope = -moved[k][0] / ramp;
        assert!(
            (charge_slope - ngspice_charge[k]).abs() < 1.0e-3 * scale,
            "{name}: charge slope {charge_slope:.6e} vs ngspice-46 {:.6e}",
            ngspice_charge[k]
        );
        assert!(
            (capacitance - charge_slope).abs() < 2.0e-4 * scale,
            "{name}: AC capacitance {capacitance:.6e} F vs its charge slope {charge_slope:.6e} \
             (ngspice-46 AC {:.6e})",
            ngspice_ac[k]
        );
    }
}

#[test]
fn native_soi_dd_capmod2_ac_matches_ngspice46_level56_oracle() {
    let model = b3soidd_n1_model_card().replace("CAPMOD = 3", "CAPMOD = 2");
    let deck = format!(
        "\
        * Native B3SOIDD CAPMOD=2 should use its own charge equations\n\
        m1 out in 0 e n1 w=4u l=1u\n\
        rload out vdd 25k\n\
        vdd vdd 0 5\n\
        vin in 0 1.2 ac 1\n\
        ve e 0 1.25\n\
        .option gmin=1e-20 itl1=200\n\
        {model}\n\
        .end\n"
    );

    let netlist = Netlist::parse(&deck).expect("deck parses");
    let ngspice_reference: [(f64, f64, f64); 3] = [
        (1.0e6, -5.98864750945694e-1, 3.012189044297493e-4),
        (1.0e9, -5.70599050583291e-1, 2.985427360741024e-1),
        (1.0e12, 2.582255591770817, 3.359900547376408e-2),
    ];
    let freqs = ngspice_reference
        .iter()
        .map(|(freq, _, _)| *freq)
        .collect::<Vec<_>>();
    let results = engine()
        .run_ac(&netlist, &freqs)
        .expect("DD CAPMOD=2 AC runs natively");

    for (result, (freq, re_ref, im_ref)) in results.iter().zip(ngspice_reference) {
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("node out in AC result");
        let v = result.voltages[idx];
        let reference_mag = re_ref.hypot(im_ref).max(1.0e-12);
        let rel = (v.re - re_ref).hypot(v.im - im_ref) / reference_mag;
        assert!(
            rel < 5.0e-5,
            "DD CAPMOD=2 AC mismatch at {freq:.3e} Hz: rspice=({:.9e},{:.9e}) ngspice=({re_ref:.9e},{im_ref:.9e}) rel={rel:.3e}",
            v.re,
            v.im
        );
    }
}

#[test]
fn native_level55_fd_self_heating_op_allocates_temperature_node() {
    let deck = "\
        * Native B3SOIFD self-heating should use an internal temperature-rise node\n\
        m1 d g s e nmos w=10u l=0.25u\n\
        vd d 0 1.5\n\
        vg g 0 1.5\n\
        vs s 0 0\n\
        ve e 0 0\n\
        .model nmos nmos level=55 shmod=1 rth0=1 cth0=1e-6 capmod=3\n\
        .options rspice_dialect=ngspice\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = engine()
        .run_dc_op(&netlist)
        .expect("B3SOIFD self-heating OP runs natively");

    let temp = op
        .try_voltage_named("m1.__temp.internal")
        .expect("self-heating temperature node");
    assert!(
        temp.is_finite() && temp >= 0.0,
        "temperature rise should be finite and non-negative, got {temp:.9e}"
    );
    assert!(
        op.branch_current_named("vd")
            .expect("VD branch current")
            .abs()
            > 0.0,
        "biased FD device should conduct"
    );
}

#[test]
fn native_level55_fd_self_heating_uses_instance_rth_cth_overrides() {
    let deck = "\
        * ngspice B3SOIFD accepts RTH0/CTH0 on the instance as well as the model\n\
        m1 d g s e nmos w=10u l=0.25u rth0=1 cth0=1e-6\n\
        vd d 0 1.5\n\
        vg g 0 1.5\n\
        vs s 0 0\n\
        ve e 0 0\n\
        .model nmos nmos level=55 shmod=1 capmod=3\n\
        .options rspice_dialect=ngspice\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = engine()
        .run_dc_op(&netlist)
        .expect("B3SOIFD instance-level self-heating OP runs natively");

    let temp = op
        .try_voltage_named("m1.__temp.internal")
        .expect("instance RTH0 should allocate the self-heating temperature node");
    assert!(
        temp.is_finite() && temp >= 0.0,
        "temperature rise should be finite and non-negative, got {temp:.9e}"
    );
}

#[test]
fn native_level57_pd_self_heating_op_allocates_temperature_node() {
    let deck = "\
        * Native B3SOIPD self-heating should use an internal temperature-rise node\n\
        m1 d g s e nmos w=10u l=0.35u\n\
        vd d 0 1.5\n\
        vg g 0 1.5\n\
        vs s 0 0\n\
        ve e 0 0\n\
        .model nmos nmos level=57 shmod=1 rth0=.01 cth0=1.46e-5 capmod=2\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = engine()
        .run_dc_op(&netlist)
        .expect("B3SOIPD self-heating OP runs natively");

    let temp = op
        .try_voltage_named("m1.__temp.internal")
        .expect("self-heating temperature node");
    assert!(
        temp.is_finite() && temp >= 0.0,
        "temperature rise should be finite and non-negative, got {temp:.9e}"
    );
    assert![
        op.branch_current_named("vd")
            .expect("VD branch current")
            .abs()
            > 0.0,
        "biased PD device should conduct"
    ];
}

#[test]
fn native_level57_pd_self_heating_inverse_mode_temp_rise_is_non_negative() {
    let deck = "\
        * In inverse mode, PD self-heating power uses ngspice's mode-selected Vds\n\
        m1 d g s e nmos w=10u l=0.35u\n\
        vd d 0 0\n\
        vg g 0 0\n\
        vs s 0 1.5\n\
        ve e 0 0\n\
        .model nmos nmos level=57 shmod=1 rth0=.01 cth0=1.46e-5 capmod=2\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = engine()
        .run_dc_op(&netlist)
        .expect("inverse-mode B3SOIPD self-heating OP runs natively");

    let temp = op
        .try_voltage_named("m1.__temp.internal")
        .expect("self-heating temperature node");
    assert!(
        temp.is_finite() && temp >= 0.0,
        "inverse-mode dissipated power should not cool the device, got {temp:.9e}"
    );
}

/// One SOI device with its four terminals driven at `[vd, vg, vs, ve]`, solved
/// for its operating point with self-heating on or off:
/// `(i(vd), i(vs), temperature rise)`, the rise 0 without self-heating.
fn soi_op(card: &str, model: &str, self_heating: bool, v: [Value; 4]) -> [Value; 3] {
    let card = if self_heating {
        card.replacen("SHMOD = 0", "SHMOD = 1", 1)
            .replacen("SHMOD =0", "SHMOD = 1", 1)
    } else {
        card.to_string()
    };
    let [vd, vg, vs, ve] = v;
    let deck = format!(
        "* SOI device operating point\n\
         vd d 0 dc {vd}\n\
         vs s 0 dc {vs}\n\
         vg g 0 dc {vg}\n\
         ve e 0 dc {ve}\n\
         m1 d g s e {model} w=10u l=0.25u\n\
         .option gmin=1e-25 itl1=500\n\
         .op\n\
         {card}\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let op = engine().run_dc_op(&netlist).expect("SOI OP converges");
    let rise = op.try_voltage_named("m1.__temp.internal");
    assert_eq!(
        rise.is_some(),
        self_heating,
        "self-heating temperature node"
    );
    [
        op.branch_current_named("vd").expect("VD branch current"),
        op.branch_current_named("vs").expect("VS branch current"),
        rise.unwrap_or(0.0),
    ]
}

/// The equivalent drain current of a self-heated device must be formed with
/// the same temperature derivative its matrix column carries, for either
/// polarity and in either mode. The corpus cards with SHMOD = 1, floating body,
/// `|vd| = |vg| = 1.5 V` against ngspice-46 (`.option gmin=1e-25 itl1=500`,
/// `op`, `set numdgt=12`, `print all`).
///
/// ngspice-46 PD forms the forward-mode current consistently
/// (b3soipdld.c:3872-3874) but adds the term in inverse mode
/// (b3soipdld.c:3931-3932), which BSIMSOI 3.1 corrected
/// (b4soild.c:10104-10107). Its inverse-mode decks therefore report terminal
/// currents that are not the device's: the mirror deck (drain and source
/// swapped) holds the same body voltage and temperature rise to all twelve
/// digits, yet NMOS i(vs) reads -3.11758526375e-3 against the forward
/// i(vd) -3.18032170901e-3, and PMOS 1.356080474777e-3 against
/// 1.367179065670e-3. The inverse-mode decks here are held to the forward
/// references, mirrored.
///
/// The self-heated load re-evaluates only part of the temperature pass and
/// keeps `phi` ambient (b3soipdld.c:590-733); a full re-evaluation at the
/// heated temperature sits 5.9e-4 away. The NMOS floating body converges
/// 7.5e-7 from ngspice-46's.
#[test]
fn native_soi_pd_self_heating_drain_current_matches_ngspice46_in_both_modes() {
    const REL: Value = 1.0e-6;
    // (card, model, sign, i(vd) forward, temperature rise) from ngspice-46.
    for (card, model, sign, current, rise) in [
        (
            pd_n1_model_card(),
            "n1",
            1.0,
            -3.18032170901e-03,
            2.385234849796,
        ),
        (
            pd_p1_model_card(),
            "p1",
            -1.0,
            1.367179065670e-03,
            1.025384316365,
        ),
    ] {
        let v = sign * 1.5;
        let [id, is, temp] = soi_op(card, model, true, [v, v, 0.0, 0.0]);
        assert_rel(&format!("PD {model} forward i(vd)"), id, current, REL);
        assert_rel(&format!("PD {model} forward i(vs)"), is, -current, REL);
        assert_rel(&format!("PD {model} forward rise"), temp, rise, REL);
        let [id, is, temp] = soi_op(card, model, true, [0.0, v, v, 0.0]);
        assert_rel(&format!("PD {model} inverse i(vs)"), is, current, REL);
        assert_rel(&format!("PD {model} inverse i(vd)"), id, -current, REL);
        assert_rel(&format!("PD {model} inverse rise"), temp, rise, REL);
    }
}

/// B3SOIFD's power row is formed against the mode-selected `Vds`/`Vgs`/`Ves`
/// (b3soifdld.c:2163-2172), so an inverse-mode device heats exactly as its
/// mirror does. ngspice-46, the corpus N1 card with SHMOD = 1, vd = 0,
/// vg = vs = 1.5 V (`.option gmin=1e-25 itl1=500`, `op`, `set numdgt=12`,
/// `print all`): the deck and its drain/source mirror agree to all twelve
/// digits. The self-heated load re-evaluates only part of the temperature
/// pass and keeps `phi` ambient (b3soifdld.c:665-800); a full re-evaluation
/// at the heated temperature sits 5.7e-4 away.
#[test]
fn native_soi_fd_self_heating_inverse_mode_matches_ngspice46_op() {
    let [id, is, temp] = soi_op(fd_n1_model_card(), "n1", true, [0.0, 1.5, 1.5, 0.0]);
    assert_rel("FD inverse i(vs)", is, -2.45747014386e-03, 1.0e-9);
    assert_rel("FD inverse i(vd)", id, 2.45747014386e-03, 1.0e-9);
    assert_rel("FD inverse rise", temp, 2.797633057124, 1.0e-9);
}

/// The self-heated FD load keeps `phi` from the ambient temperature pass
/// (b3soifdld.c:361, 709-714), so its operating point runs on past the
/// temperature at which `ni` reaches NCH and `2 Vtm ln(NCH / ni)` would turn
/// negative: 847.8 K, a 547.6 K rise, for the corpus N1 card. ngspice-46, the
/// card with SHMOD = 1, vd = vg = 2.5 V (`.option gmin=1e-25 itl1=500`, `op`,
/// `set numdgt=12`, `print all`).
#[test]
fn native_soi_fd_self_heats_past_the_temperature_where_ni_reaches_nch() {
    for (rth0, current, rise) in [
        ("1", -2.10111247009e-03, 6.644301025665e+02),
        ("10", -5.37696345669e-04, 1.700345141864e+03),
    ] {
        let card = fd_n1_model_card().replacen("RTH0     = .006", &format!("RTH0     = {rth0}"), 1);
        assert!(card.contains(&format!("RTH0     = {rth0}")));
        let [id, _, temp] = soi_op(&card, "n1", true, [2.5, 2.5, 0.0, 0.0]);
        assert_rel(&format!("FD RTH0 {rth0} rise"), temp, rise, 1.0e-9);
        assert_rel(&format!("FD RTH0 {rth0} i(vd)"), id, current, 1.0e-9);
    }
}

/// A complementary pair of cards, `(n1, p1)`: the corpus N1 card with
/// `nsub` replaced so that NSUB = NCH, which zeroes the type-signed back-gate
/// flatband `vfbb`, and its twin with the type flipped and `vth0` replaced
/// (U0 is given; VTH0 and U0 are the only polarity-dependent DC and charge
/// defaults).
fn complementary_cards(card: &str, nsub: [&str; 2], vth0: [&str; 2]) -> (String, String) {
    let nmos = card.replace(nsub[0], nsub[1]);
    let pmos = nmos
        .replace("N1  NMOS", "P1  PMOS")
        .replace(vth0[0], vth0[1]);
    assert!(nmos.contains(nsub[1]) && pmos.contains("P1  PMOS") && pmos.contains(vth0[1]));
    (nmos, pmos)
}

fn fd_complementary_cards() -> (String, String) {
    complementary_cards(
        fd_n1_model_card(),
        ["NSUB = 1E+15", "NSUB = 3.3E+17"],
        ["VTH0 = .52", "VTH0 = -.52"],
    )
}

fn pd_complementary_cards() -> (String, String) {
    complementary_cards(
        pd_n1_model_card(),
        ["NSUB    = -1E+15", "NSUB    = 4.7E+17"],
        ["VTH0 = .42", "VTH0 = -.42"],
    )
}

/// ngspice-46 FD (BSIMSOI 2.1) keeps the self-heating term of the equivalent
/// drain current inside the type factor (b3soifdld.c:3017-3018, 3072-3073),
/// so its PMOS answer cannot be the reference. The complementary FD pair
/// (NSUB = NCH = 3.3e17, VTH0 = -0.52) is. With self-heating off, ngspice-46
/// (`.option gmin=1e-25 itl1=500`, `op`, `set numdgt=15`, `print all`)
/// negates the NMOS currents into the PMOS ones to 14 digits at every point
/// below. With SHMOD = 1 the two temperature rises still agree to 13 digits,
/// yet ngspice's PMOS i(vd) reads 2.399540695105298e-3 against the NMOS
/// -2.43347664893755e-3. NMOS is untouched by the type factor, so the PMOS
/// twin must equal its NMOS mirror.
#[test]
fn native_soi_fd_pmos_self_heating_mirrors_its_nmos_complement() {
    let (nmos, pmos) = fd_complementary_cards();
    // NMOS `[vd, vg, vs, ve]` -> ngspice-46 NMOS self-heated (i(vd), rise).
    for (v, current, rise) in [
        (
            [1.5, 1.5, 0.0, 0.0],
            -2.43347664893755e-03,
            2.770318383651581,
        ),
        (
            [0.1, 1.0, 0.0, 0.0],
            -2.72435701406877e-04,
            2.067641597739049e-02,
        ),
        (
            [1.0, 0.4, 0.0, 0.0],
            -3.49161780157905e-06,
            2.649951593227028e-03,
        ),
        (
            [1.5, 1.2, 0.0, 1.0],
            -1.68654009529990e-03,
            1.919990903884244,
        ),
        (
            [0.0, 1.5, 1.5, 0.0],
            2.433476648937546e-03,
            2.770318383651581,
        ),
    ] {
        for self_heating in [false, true] {
            let n = soi_op(&nmos, "n1", self_heating, v);
            let p = soi_op(&pmos, "p1", self_heating, v.map(|x| -x));
            let at = format!("v={v:?} sh={self_heating}");
            assert_rel(&format!("{at} i(vd)"), p[0], -n[0], 1.0e-9);
            assert_rel(&format!("{at} i(vs)"), p[1], -n[1], 1.0e-9);
            assert!(
                (p[2] - n[2]).abs() <= 1.0e-9 * n[2].abs(),
                "{at}: PMOS rise {:.12e} K, NMOS {:.12e} K",
                p[2],
                n[2]
            );
            if self_heating {
                assert_rel(&format!("{at} NMOS i(vd)"), n[0], current, 1.0e-9);
                assert_rel(&format!("{at} NMOS rise"), n[2], rise, 1.0e-9);
            }
        }
    }
}

/// One self-heated SOI device under a 20 ps gate ramp to 1.5 V at
/// vd = 1.5 V, every voltage times `sign`, over 100 ps:
/// `(time, [i(vd), i(vs), i(vg), i(ve)], temperature rise)`.
fn soi_self_heating_gate_ramp(
    card: &str,
    model: &str,
    sign: Value,
) -> (Vec<Value>, [Vec<Value>; 4], Vec<Value>) {
    let card = card
        .replacen("SHMOD = 0", "SHMOD = 1", 1)
        .replacen("SHMOD =0", "SHMOD = 1", 1);
    let v = sign * 1.5;
    let deck = format!(
        "* SOI self-heating gate ramp\n\
         vd d 0 dc {v}\n\
         vs s 0 dc 0\n\
         vg g 0 pwl(0 0 20p {v})\n\
         ve e 0 dc 0\n\
         m1 d g s e {model} w=10u l=0.25u\n\
         .option gmin=1e-25 itl1=500\n\
         {card}\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("gate-ramp deck parses");
    let result = engine()
        .run_tran(&netlist, 100.0e-12, 1.0e-12)
        .expect("self-heating gate ramp runs");
    let currents = ["vd", "vs", "vg", "ve"].map(|name| {
        let branch = result
            .branch_names
            .iter()
            .position(|branch| branch.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("missing branch {name} in {:?}", result.branch_names));
        result.branch_currents[branch].clone()
    });
    let rise =
        transient_node_series(&result.node_names, &result.voltages, "m1.__temp.internal").to_vec();
    (result.time, currents, rise)
}

/// A self-heated charge companion must subtract the same temperature
/// derivative its matrix column carries. ngspice-46 FD and PD sign the column
/// by the type but subtract it inside the type flip (b3soifdld.c:2804-2886,
/// 2980-2987, 3125; b3soipdld.c:3661-3741, 3835-3842, 3987), so every PMOS
/// charge row carries a phantom 2*gc_t*delTemp. The complementary FD and PD
/// pairs (NSUB = NCH, VTH0 negated, no source/drain area) under this gate ramp
/// with self-heating off negate in ngspice-46 to every printed digit (`tran 1p
/// 100p 0 1p`, `wrdata` at `numdgt=15`); with SHMOD = 1 the PMOS FD gate draws
/// 2.34e-4 A at 100 ps, where the NMOS draws 2.2e-15 A. So the PMOS twin must
/// equal its NMOS mirror over the whole ramp.
#[test]
fn native_soi_pmos_self_heating_transient_mirrors_its_nmos_complement() {
    for (family, (nmos, pmos)) in [
        ("FD", fd_complementary_cards()),
        ("PD", pd_complementary_cards()),
    ] {
        let (n_time, n_currents, n_rise) = soi_self_heating_gate_ramp(&nmos, "n1", 1.0);
        let (p_time, p_currents, p_rise) = soi_self_heating_gate_ramp(&pmos, "p1", -1.0);
        assert_eq!(
            n_time, p_time,
            "{family}: the mirrored ramps take the same steps"
        );
        for (name, (n, p)) in ["i(vd)", "i(vs)", "i(vg)", "i(ve)"]
            .iter()
            .zip(n_currents.iter().zip(&p_currents))
        {
            let scale = n.iter().fold(0.0, |m: Value, x| m.max(x.abs()));
            for (k, (n, p)) in n.iter().zip(p).enumerate() {
                assert!(
                    (p + n).abs() <= 1.0e-9 * scale,
                    "{family} {name} at t={:.4e}: PMOS {p:.12e} A, NMOS {n:.12e} A",
                    n_time[k]
                );
            }
        }
        let scale = n_rise.iter().fold(0.0, |m: Value, x| m.max(x.abs()));
        for (k, (n, p)) in n_rise.iter().zip(&p_rise).enumerate() {
            assert!(
                (p - n).abs() <= 1.0e-9 * scale,
                "{family} rise at t={:.4e}: PMOS {p:.12e} K, NMOS {n:.12e} K",
                n_time[k]
            );
        }
    }
}

/// The gain stage's AC against Xyce 7.10's regression gold. RSpice stamps
/// the derivatives of Xyce's charges (`device_engine_roundtrip` holds every
/// entry to a difference quotient); Xyce's CAPMOD 2 capacitances leave terms out of
/// those derivatives, so the response sits 1.3e-6 from Xyce's.
#[test]
fn xyce_level10_soimod1_capmod2_dd_ac_bounds_xyce710_delta() {
    let deck = "\
        * Xyce LEVEL=10 SOIMOD=1 CAPMOD=2 routes to native DD charge model\n\
        m1 3 2 0 0 nmos w=4u l=1u\n\
        rsource 1 2 100k\n\
        rload 3 vdd 25k\n\
        vdd1 vdd 0 5\n\
        vin 1 0 1.44 ac .1\n\
        .model nmos nmos level=10 soimod=1 capmod=2 shmod=0 rsh=0\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let xyce_reference: [(f64, f64, f64); 4] = [
        (1.0e6, -3.80268211e-1, 3.55367453e-3),
        (1.0e7, -3.77068848e-1, 3.52434178e-2),
        (1.0e8, -2.03231156e-1, 1.93053377e-1),
        (1.0e9, 2.77946796e-3, 4.10060511e-2),
    ];
    let freqs = xyce_reference
        .iter()
        .map(|(freq, _, _)| *freq)
        .collect::<Vec<_>>();
    let results = engine()
        .run_ac(&netlist, &freqs)
        .expect("LEVEL=10 SOIMOD=1 CAPMOD=2 DD AC runs natively");

    for (result, (freq, re_ref, im_ref)) in results.iter().zip(xyce_reference) {
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("3"))
            .expect("node 3 in AC result");
        let v = result.voltages[idx];
        let reference_mag = re_ref.hypot(im_ref).max(1.0e-12);
        let rel = (v.re - re_ref).hypot(v.im - im_ref) / reference_mag;
        assert!(
            rel < 2.0e-6,
            "LEVEL=10 SOIMOD=1 CAPMOD=2 Xyce compatibility delta at {freq:.3e} Hz exceeded bound: rspice=({:.9e},{:.9e}) xyce=({re_ref:.9e},{im_ref:.9e}) rel={rel:.3e}",
            v.re,
            v.im
        );
    }
}

/// Charge through each terminal of a Xyce LEVEL=10 SOIMOD=1 device over a
/// bias ramp, `[vd, vg, vs, ve, vp]`: the integral of each source current
/// over a 1 ps-step transient, which is how Xyce 7.10's `.measure tran
/// INTEG` reports it (0.1 ps steps, trapezoidal).
fn xyce_soimod1_terminal_charges(
    capmod: u8,
    drain: &str,
    gate: &str,
    source: Value,
    body: Value,
) -> [Value; 5] {
    let deck = format!(
        "* Xyce LEVEL=10 SOIMOD=1 terminal charge ramp\n\
         vd d 0 pwl({drain})\n\
         vg g 0 pwl({gate})\n\
         vs s 0 {source}\n\
         ve e 0 0\n\
         vp p 0 {body}\n\
         m1 d g s e p nmos w=4u l=1u\n\
         .model nmos nmos level=10 soimod=1 capmod={capmod} shmod=0 rsh=0\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("charge-ramp deck parses");
    let result = engine()
        .run_tran(&netlist, 2.0e-9, 1.0e-12)
        .expect("charge-ramp transient runs");
    ["vd", "vg", "vs", "ve", "vp"].map(|name| {
        let branch = result
            .branch_names
            .iter()
            .position(|branch| branch.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("missing branch {name} in {:?}", result.branch_names));
        let current = &result.branch_currents[branch];
        (1..result.time.len())
            .map(|k| 0.5 * (current[k] + current[k - 1]) * (result.time[k] - result.time[k - 1]))
            .sum()
    })
}

/// `(drain pwl, gate pwl, vs, vp)`: inverse mode (vs = 1.5 V above a
/// 0.2 -> 0.5 V drain, gate 1.4 -> 1.8 V) and forward mode (drain
/// 1.5 -> 1.0 V over a grounded source, gate 0.6 -> 1.2 V), body tied.
const XYCE_INVERSE_RAMP: (&str, &str, Value, Value) = (
    "0 0.2 0.2n 0.2 1.2n 0.5",
    "0 1.4 0.2n 1.4 1.2n 1.8",
    1.5,
    0.6,
);
const XYCE_FORWARD_RAMP: (&str, &str, Value, Value) = (
    "0 1.5 0.2n 1.5 1.2n 1.0",
    "0 0.6 0.2n 0.6 1.2n 1.2",
    0.0,
    0.4,
);

fn assert_terminal_charges_match_xyce(
    label: &str,
    capmod: u8,
    ramp: (&str, &str, Value, Value),
    xyce: [Value; 5],
) {
    let (drain, gate, source, body) = ramp;
    let charges = xyce_soimod1_terminal_charges(capmod, drain, gate, source, body);
    for ((name, charge), reference) in ["QD", "QG", "QS", "QE", "QP"].iter().zip(charges).zip(xyce)
    {
        if reference == 0.0 {
            // No DC path and no capacitance reaches the back gate's source.
            assert!(
                charge.abs() <= 1.0e-21,
                "{label} {name}={charge:.6e} C, Xyce 0"
            );
        } else {
            assert_rel(&format!("{label} {name}"), charge, reference, 5.0e-6);
        }
    }
}

/// CAPMOD 2's back-gate charge Qe1 = CboxWL (Ves - Vfbb - Vbs) takes the
/// mode-frame Ves (N_DEV_MOSFET_B3SOI.C:9382, 12335): in inverse mode the
/// back gate is referenced to the drain. Against the unswapped Ves the back gate
/// moved -1.4e-16 C over the inverse ramp and the body 4% too much charge.
#[test]
fn xyce_level10_capmod2_terminal_charges_match_xyce710_in_both_modes() {
    assert_terminal_charges_match_xyce(
        "inverse CAPMOD 2",
        2,
        XYCE_INVERSE_RAMP,
        [
            2.919651e-14,
            -3.208308e-15,
            -2.920155e-14,
            0.0,
            3.213344e-15,
        ],
    );
    assert_terminal_charges_match_xyce(
        "forward CAPMOD 2",
        2,
        XYCE_FORWARD_RAMP,
        [
            -1.761704e-14,
            -6.979503e-15,
            2.158814e-14,
            0.0,
            3.008401e-15,
        ],
    );
}

/// Xyce's CAPMOD 3 is its own charge-centroid model
/// (N_DEV_MOSFET_B3SOI.C:12409-12792), with DTOXCV, ACDE and MOIN, not
/// ngspice B3SOIDD's CAPMOD 3: run through ngspice's equations, the inverse
/// gate charge came out +8.8e-16 C against Xyce's -2.2e-15 C.
#[test]
fn xyce_level10_capmod3_terminal_charges_match_xyce710_in_both_modes() {
    assert_terminal_charges_match_xyce(
        "inverse CAPMOD 3",
        3,
        XYCE_INVERSE_RAMP,
        [
            2.923423e-14,
            -2.231235e-15,
            -2.952223e-14,
            0.0,
            2.519241e-15,
        ],
    );
    assert_terminal_charges_match_xyce(
        "forward CAPMOD 3",
        3,
        XYCE_FORWARD_RAMP,
        [
            -1.661806e-14,
            -7.406965e-15,
            2.142603e-14,
            0.0,
            2.598990e-15,
        ],
    );
}

#[test]
fn xyce_level10_soimod1_self_heating_ac_bounds_xyce710_delta() {
    let deck = format!(
        "\
        * Xyce ACtests/bsim3soi/gain-stagesoi.cir with nmos_3_2.mod\n\
        m1 3 2 0 0 nmos w=4u l=1u\n\
        rsource 1 2 100k\n\
        rload 3 vdd 25k\n\
        vdd1 vdd 0 5\n\
        vin 1 0 1.44 ac .1\n\
        {}\n\
        .end\n",
        xyce_bsim3soi_self_heating_model_card()
    );

    let netlist = Netlist::parse(&deck).expect("deck parses");
    let xyce_reference: [(f64, f64, f64); 4] = [
        (1.0e2, -2.38326508e-2, 1.12247799e-6),
        (1.0e6, -2.37515427e-2, 5.71821269e-4),
        (1.0e8, -3.23776652e-3, 8.94195047e-3),
        (1.0e9, 6.08258996e-4, 9.79155551e-4),
    ];
    let freqs = xyce_reference
        .iter()
        .map(|(freq, _, _)| *freq)
        .collect::<Vec<_>>();

    let results = engine()
        .run_ac(&netlist, &freqs)
        .expect("LEVEL=10 SOIMOD=1 SHMOD=1 AC runs natively");

    for (result, (freq, re_ref, im_ref)) in results.iter().zip(xyce_reference) {
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("3"))
            .expect("node 3 in AC result");
        let v = result.voltages[idx];
        let reference_mag = re_ref.hypot(im_ref).max(1.0e-12);
        let rel = (v.re - re_ref).hypot(v.im - im_ref) / reference_mag;
        // Measured: 7.2e-5 at 100 Hz, 1.2e-5 at 1 MHz, 1e-10 above.
        assert!(
            rel < 1.0e-4,
            "LEVEL=10 SOIMOD=1 SHMOD=1 Xyce AC compatibility delta at {freq:.3e} Hz exceeded bound: rspice=({:.9e},{:.9e}) xyce=({re_ref:.9e},{im_ref:.9e}) rel={rel:.3e}",
            v.re,
            v.im
        );
    }
}

#[test]
fn xyce_level10_soimod1_self_heating_transient_cth_sets_thermal_lag() {
    let run = |cth0: Value| {
        let model = xyce_bsim3soi_self_heating_model_card_with_cth(cth0);
        let deck = format!(
            "\
            * LEVEL=10 SOIMOD=1 SHMOD=1 transient thermal pole check\n\
            m1 out in 0 0 nmos w=4u l=1u\n\
            rload out vdd 25k\n\
            vdd vdd 0 5\n\
            vin in 0 pulse(0 1.44 0 20p 20p 2n 4n)\n\
            {model}\n\
            .tran 0.02n 2n\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("self-heating transient deck parses");
        let result = engine()
            .run_tran(&netlist, 2.0e-9, 0.02e-9)
            .expect("self-heating transient runs");
        let temp =
            transient_node_series(&result.node_names, &result.voltages, "m1.__temp.internal");
        (result.time, temp.to_vec())
    };

    let (fast_time, fast_temp) = run(1.0e-8);
    let (slow_time, slow_temp) = run(1.0e-5);

    let sample_time = 2.0e-9;
    let fast = interpolate(&fast_time, &fast_temp, sample_time);
    let slow = interpolate(&slow_time, &slow_temp, sample_time);
    assert!(
        slow.is_finite() && slow > 0.0,
        "slow CTH0 temp rise should be finite and positive, got {slow:.9e}"
    );
    assert!(
        fast > 5.0 * slow,
        "smaller CTH0 should rise faster at {sample_time:.3e}s: fast={fast:.9e}, slow={slow:.9e}"
    );
}

#[test]
fn native_soi_fd_dd_capmod3_charge_analyses_stay_allowed() {
    for level in [55, 56] {
        let deck = format!(
            "\
            * FD/DD native dynamic charge support keeps CAPMOD=3 available\n\
            m1 out in in 0 nmos w=4u l=1u\n\
            rload out vdd 25k\n\
            vdd vdd 0 5\n\
            vin in 0 1.2 ac 1\n\
            .model nmos nmos level={level} capmod=3\n\
            .options rspice_dialect=ngspice\n\
            .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        engine()
            .run_ac(&netlist, &[1.0e6])
            .unwrap_or_else(|err| panic!("LEVEL={level} CAPMOD=3 AC should run: {err}"));
    }
}

#[test]
fn native_soi_fd_rsh_series_resistance_matches_ngspice46_op() {
    let deck = "\
        * FD sheet resistance lowers to drain/source prime resistors\n\
        m1 d g s 0 nmos w=4u l=1u nrd=1.5 nrs=0.5\n\
        vd d 0 5\n\
        vg g 0 1.2\n\
        vs s 0 0\n\
        .model nmos nmos level=55 rsh=10 capmod=2\n\
        .options rspice_dialect=ngspice\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = engine()
        .run_dc_op(&netlist)
        .expect("B3SOIFD RSH operating point runs");

    assert_rel(
        "FD I(VD)",
        op.branch_current_named("vd").expect("VD branch current"),
        -1.2135878862951088e-7,
        5.0e-5,
    );
    assert_rel(
        "FD I(VS)",
        op.branch_current_named("vs").expect("VS branch current"),
        1.21354988565947605e-7,
        2.0e-5,
    );
    assert_rel(
        "FD V(M1.__dint)",
        op.try_voltage_named("M1.__dint")
            .expect("FD internal drain prime"),
        4.999998179615,
        2.0e-8,
    );
    assert_rel(
        "FD V(M1.__sint)",
        op.try_voltage_named("M1.__sint")
            .expect("FD internal source prime"),
        6.06775e-7,
        2.0e-5,
    );
}

/// In inverse mode (vds < 0) the source prime is the mode drain, so the
/// mode-drain junction's linearization belongs on the source-prime row with
/// its `vds` derivative on the source-prime column. A tied, forward-biased
/// body makes that junction carry real current: every terminal current must
/// match ngspice-46, and the device's terminal currents must sum to zero.
#[test]
fn native_soi_dd_inverse_mode_terminal_currents_match_ngspice46_op() {
    // (vs, vb) -> ngspice-46 (i(vd), i(vs), i(vb)) with vd = vg = ve = 0.
    for (vs, vb, reference) in [
        (
            0.2,
            0.75,
            [2.2702317583e-07, -1.340042575e-07, -9.301891836e-08],
        ),
        (
            0.5,
            1.0,
            [8.3876307170e-05, -4.695612585e-05, -3.692018132e-05],
        ),
    ] {
        let deck = format!(
            "* B3SOIDD tied body in inverse mode\n\
             vd d 0 dc 0\n\
             vs s 0 dc {vs}\n\
             vg g 0 dc 0\n\
             ve e 0 dc 0\n\
             vb b 0 dc {vb}\n\
             m1 d g s e b n1 w=10u l=0.25u\n\
             .option gmin=1e-25 itl1=500\n\
             .op\n\
             {}\n\
             .end\n",
            b3soidd_n1_model_card()
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let op = engine()
            .run_dc_op(&netlist)
            .expect("inverse-mode OP converges");
        // Sources in deck order: vd, vs, vg, ve, vb.
        let currents = [
            op.branch_currents[0],
            op.branch_currents[1],
            op.branch_currents[4],
        ];
        for ((name, current), reference) in ["i(vd)", "i(vs)", "i(vb)"]
            .iter()
            .zip(currents)
            .zip(reference)
        {
            assert!(
                (current - reference).abs() <= 1e-8 * reference.abs(),
                "vs={vs} vb={vb}: {name}={current:.10e} vs ngspice {reference:.10e}"
            );
        }
        let total: f64 = op.branch_currents.iter().sum();
        assert!(
            total.abs() <= 1e-18,
            "vs={vs} vb={vb}: terminal currents sum to {total:.3e} A"
        );
    }
}

/// The same inverse-mode source-prime junction columns on B3SOIPD: a tied,
/// forward-biased body in inverse mode, for NMOS and PMOS, against ngspice-46.
#[test]
fn native_soi_pd_inverse_mode_terminal_currents_match_ngspice46_op() {
    // ngspice-46 binds a fifth B3SOIPD node to `bNodeExt` but takes the
    // floating-body branch when `pNodeExt` is unset (b3soipddef.h:39-41,
    // b3soipdset.c:1171-1175), so its five-node tie floats. The references
    // come from the seven-node form `m1 d g s e b 0 b <model> w=10u l=0.25u`
    // (body b, temperature node ground, contact b): the body is the external
    // node b, as in RSpice's five-node ideal tie. Run with
    // `ngspice_con -b`, `.option gmin=1e-25 itl1=500`, `op`, `print all`,
    // `set numdgt=12`, and the corpus card with RBODY = 0.
    // (model, sign, |vs|, |vb|) -> ngspice-46 (i(vd), i(vs), i(vb)) with
    // vd = vg = ve = 0; PMOS takes vs and vb negative.
    for (card, sign, vs, vb, reference) in [
        (
            pd_n1_model_card(),
            1.0,
            0.2,
            0.75,
            [2.536863208511e-06, -1.12537394904e-06, -1.41148925947e-06],
        ),
        (
            pd_n1_model_card(),
            1.0,
            0.4,
            0.8,
            [1.065179941117e-05, -2.89779804137e-06, -7.75400136980e-06],
        ),
        (
            pd_p1_model_card(),
            -1.0,
            0.4,
            0.8,
            [-1.02648945857e-05, 2.510893215876e-06, 7.754001369809e-06],
        ),
    ] {
        let (model, vs, vb) = if sign > 0.0 {
            ("n1", vs, vb)
        } else {
            ("p1", -vs, -vb)
        };
        let deck = format!(
            "* B3SOIPD tied body in inverse mode\n\
             vd d 0 dc 0\n\
             vs s 0 dc {vs}\n\
             vg g 0 dc 0\n\
             ve e 0 dc 0\n\
             vb b 0 dc {vb}\n\
             m1 d g s e b {model} w=10u l=0.25u\n\
             .option gmin=1e-25 itl1=500\n\
             .op\n\
             {}\n\
             .end\n",
            card.replace("RBODY = 1e0 ", "RBODY = 0.0 ")
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let op = engine()
            .run_dc_op(&netlist)
            .expect("inverse-mode OP converges");
        // Sources in deck order: vd, vs, vg, ve, vb.
        let currents = [
            op.branch_currents[0],
            op.branch_currents[1],
            op.branch_currents[4],
        ];
        for ((name, current), reference) in ["i(vd)", "i(vs)", "i(vb)"]
            .iter()
            .zip(currents)
            .zip(reference)
        {
            assert!(
                (current - reference).abs() <= 1e-8 * reference.abs(),
                "{model} vs={vs} vb={vb}: {name}={current:.10e} vs ngspice {reference:.10e}"
            );
        }
        let total: f64 = op.branch_currents.iter().sum();
        assert!(
            total.abs() <= 1e-18,
            "{model} vs={vs} vb={vb}: terminal currents sum to {total:.3e} A"
        );
    }
}

/// B3SOIPD moves its gate-sidewall junction potential and capacitance with the
/// device temperature through TPBSWG and TCJSWG (b3soipdld.c:3359-3373). The
/// corpus N1 card with CJSWG = 1e-9, TCJSWG = 5e-3, TPBSWG = 2e-3 and the body
/// tied, at 127 C against TNOM = 27 C: the body sits at -1 V behind 100 kOhm,
/// so v(b) carries the body capacitance. ngspice-46, seven-node form
/// `m1 d g s e b 0 b` (`.option gmin=1e-25 itl1=500`, `ac dec 1 1e6 1e9`,
/// `set numdgt=12`); without the two coefficients it reads 0.398 - 0.490j at
/// 100 MHz.
#[test]
fn native_soi_pd_gate_sidewall_junction_temperature_matches_ngspice46_ac() {
    let card = pd_n1_model_card()
        .replace("RBODY = 1e0 ", "RBODY = 0.0 ")
        .replace("CJSWG = 1e-12", "CJSWG = 1e-9")
        .replace("TCJSWG=1e-4", "TCJSWG=5e-3 TPBSWG=2e-3");
    assert!(card.contains("RBODY = 0.0 ") && card.contains("CJSWG = 1e-9"));
    assert!(card.contains("TPBSWG=2e-3"));
    let deck = format!(
        "* B3SOIPD gate-sidewall junction temperature\n\
         vd d 0 dc 0\n\
         vs s 0 dc 0\n\
         vg g 0 dc 0\n\
         ve e 0 dc 0\n\
         vb bs 0 dc -1 ac 1\n\
         rb bs b 100k\n\
         m1 d g s e b n1 w=10u l=0.25u\n\
         .option gmin=1e-25 itl1=500\n\
         .temp 127\n\
         {card}\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    // (frequency, re v(b), im v(b)) from ngspice-46.
    let reference = [
        (1.0e6, 9.996035490658e-01, -1.59583594080e-02),
        (1.0e7, 9.750081612204e-01, -1.55657016995e-01),
        (1.0e8, 2.817523895612e-01, -4.49808916834e-01),
        (1.0e9, 3.907661337201e-03, -6.23845964954e-02),
    ];
    let freqs: Vec<Value> = reference.iter().map(|&(freq, _, _)| freq).collect();
    let results = engine()
        .run_ac(&netlist, &freqs)
        .expect("PD sidewall AC runs");
    for (result, (freq, re, im)) in results.iter().zip(reference) {
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("b"))
            .expect("node b in AC result");
        let v = result.voltages[idx];
        let rel = (v.re - re).hypot(v.im - im) / re.hypot(im);
        assert!(
            rel < 1.0e-9,
            "v(b) at {freq:.0e} Hz: rspice=({:.9e},{:.9e}) ngspice=({re:.9e},{im:.9e}) rel={rel:.3e}",
            v.re,
            v.im
        );
    }
}

/// ngspice-46 B3SOIDD has no TCJSWG or TPBSWG (it ignores both as
/// unrecognized): its intrinsic gate-sidewall junction keeps PBSWG and CJSWG
/// at every temperature and spans the DC width weff, not weffCV
/// (b3soiddld.c:3440-3444). The corpus N1 card with CJSWG = 1e-9,
/// TCJSWG = 5e-3, TPBSWG = 2e-3 and DWC = 5e-8 (so weffCV < weff) and the body
/// tied, at 127 C against TNOM = 27 C: the body sits at -1 V behind 100 kOhm,
/// so v(b) carries the body capacitance. ngspice-46 (`.option gmin=1e-25
/// itl1=500`, `ac dec 1 1e6 1e9`, `set numdgt=12`) reads the same with or
/// without the two coefficients.
#[test]
fn native_soi_dd_gate_sidewall_junction_holds_over_temperature_like_ngspice46_ac() {
    let card = b3soidd_n1_model_card()
        .replace("CJSWG = 5e-10", "CJSWG = 1e-9 TCJSWG=5e-3 TPBSWG=2e-3")
        .replace("WINT = 0 ", "WINT = 0 DWC = 5e-8 ");
    assert!(card.contains("TPBSWG=2e-3") && card.contains("DWC = 5e-8"));
    let deck = format!(
        "* B3SOIDD gate-sidewall junction temperature\n\
         vd d 0 dc 0\n\
         vs s 0 dc 0\n\
         vg g 0 dc 0\n\
         ve e 0 dc 0\n\
         vb bs 0 dc -1 ac 1\n\
         rb bs b 100k\n\
         m1 d g s e b n1 w=10u l=0.25u\n\
         .option gmin=1e-25 itl1=500\n\
         .temp 127\n\
         {card}\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    // (frequency, re v(b), im v(b)) from ngspice-46.
    let reference = [
        (1.0e6, 9.876112482868e-01, -1.10613157193e-01),
        (1.0e7, 4.435738927447e-01, -4.96805892095e-01),
        (1.0e8, 7.908790654306e-03, -8.85790137939e-02),
        (1.0e9, 7.971202802794e-05, -8.92780342640e-03),
    ];
    let freqs: Vec<Value> = reference.iter().map(|&(freq, _, _)| freq).collect();
    let results = engine()
        .run_ac(&netlist, &freqs)
        .expect("DD sidewall AC runs");
    for (result, (freq, re, im)) in results.iter().zip(reference) {
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("b"))
            .expect("node b in AC result");
        let v = result.voltages[idx];
        let rel = (v.re - re).hypot(v.im - im) / re.hypot(im);
        assert!(
            rel < 1.0e-9,
            "v(b) at {freq:.0e} Hz: rspice=({:.9e},{:.9e}) ngspice=({re:.9e},{im:.9e}) rel={rel:.3e}",
            v.re,
            v.im
        );
    }
}

/// A floating-body B3SOIDD gain stage at vin = 0.3 V. Its direct Newton
/// fails in both simulators: the body node runs away below the source (to
/// -9.7 kV in ngspice-46). ngspice restarts each operating-point aid from a
/// fresh vector and converges; restarting the aids from the runaway iterate
/// ended in ConvergenceFailed(2000).
#[test]
fn native_soi_dd_floating_body_gain_stage_op_matches_ngspice46() {
    let deck = format!(
        "* B3SOIDD gain stage, floating body, vin 0.3 V\n\
         m1 out in 0 e n1 w=4u l=1u\n\
         rload out vdd 25k\n\
         vdd vdd 0 5\n\
         vin in 0 0.3\n\
         ve e 0 1.25\n\
         .option gmin=1e-20 itl1=200\n\
         .op\n\
         {}\n\
         .end\n",
        b3soidd_n1_model_card()
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let op = engine()
        .run_dc_op(&netlist)
        .expect("the floating-body gain stage converges");
    assert_rel(
        "V(out)",
        op.try_voltage_named("out").expect("output node"),
        4.840294351021,
        1.0e-10,
    );
    assert_rel(
        "V(body)",
        op.try_voltage_named("M1.__body.internal")
            .expect("floating body node"),
        8.163575553944e-1,
        1.0e-10,
    );
    assert_rel(
        "I(vdd)",
        op.branch_current_named("vdd").expect("VDD branch current"),
        -6.38822595917e-6,
        1.0e-10,
    );
}

#[test]
fn native_soi_dd_rsh_series_resistance_matches_ngspice46_op() {
    let deck = "\
        * DD sheet resistance lowers to drain/source prime resistors\n\
        m1 d g s 0 nmos w=4u l=1u nrd=1.5 nrs=0.5\n\
        vd d 0 5\n\
        vg g 0 1.2\n\
        vs s 0 0\n\
        .model nmos nmos level=56 rsh=10 capmod=2\n\
        .op\n\
        .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = engine()
        .run_dc_op(&netlist)
        .expect("B3SOIDD RSH operating point runs");

    assert_rel(
        "DD I(VD)",
        op.branch_current_named("vd").expect("VD branch current"),
        1.74762808391459856e-7,
        5.0e-5,
    );
    assert_rel(
        "DD I(VS)",
        op.branch_current_named("vs").expect("VS branch current"),
        -1.7476660845898979e-7,
        2.0e-5,
    );
    assert_rel(
        "DD V(M1.__dint)",
        op.try_voltage_named("M1.__dint")
            .expect("DD internal drain prime"),
        5.000002621442,
        2.0e-8,
    );
    assert_rel(
        "DD V(M1.__sint)",
        op.try_voltage_named("M1.__sint")
            .expect("DD internal source prime"),
        -8.73835e-7,
        2.0e-5,
    );
}

fn default_pd_geometry() -> B3SoiPdGeometry {
    B3SoiPdGeometry {
        l: 1.0e-6,
        w: 4.0e-6,
        drain_area: 0.0,
        source_area: 0.0,
        drain_squares: 1.0,
        source_squares: 1.0,
        drain_perimeter: 0.0,
        source_perimeter: 0.0,
        body_squares: 1.0,
        rth0: 0.0,
        cth0: 0.0,
        nseg: 1.0,
        frbody: 1.0,
    }
}

fn pd_model_consts(model: &B3SoiPdModel) -> ModelConsts {
    ModelConsts {
        cap_mod: model.cap_mod,
        cox: model.cox,
        cbox: model.cbox,
        csi: model.csi,
        csieff: model.csieff,
        qsi: model.qsi,
        qsieff: model.qsieff,
        adice: model.adice,
        tox: model.tox,
        dtoxcv: model.dtoxcv,
        tsi: model.tsi,
        xj: model.xj,
        charge_q: CHARGE_Q,
        mob_mod: model.mob_mod,
        cboxt: model.cboxt,
        xpart: model.xpart,
        tt: model.tt,
        mjswg: model.body_jct_gate_side_grading_coeff,
        phibswg: model.gate_sidewall_jct_potential.max(0.1),
        cjswg: model.unit_length_gate_sidewall_jct_cap,
        tpbswg: model.tpbswg,
        tcjswg: model.tcjswg,
        mtype: model.mtype,
    }
}

fn assert_rel(what: &str, got: Value, reference: Value, rel_tol: Value) {
    let denom = reference.abs().max(1.0e-30);
    let rel = (got - reference).abs() / denom;
    assert!(
        rel <= rel_tol,
        "{what}: rspice={got:.9e} oracle={reference:.9e} rel={rel:.3e}"
    );
}

fn transient_node_series<'a>(
    names: &[String],
    voltages: &'a [Vec<Value>],
    node_name: &str,
) -> &'a [Value] {
    let node = names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node_name))
        .unwrap_or_else(|| panic!("missing node {node_name} in {:?}", names));
    &voltages[node]
}

#[test]
fn xyce_level10_default_gain_stage_matches_ngspice46_pd_ac_and_bounds_xyce710_delta() {
    let netlist = Netlist::parse(xyce_level10_default_gain_stage()).expect("deck parses");

    // ngspice-46 LEVEL=57 AC reference for the equivalent PD model. Xyce's
    // LEVEL=10 gold agrees on the DC point but diverges in the high-frequency
    // AC capacitance path, so the native PD port is pinned to ngspice here and
    // the Xyce values below are kept as bounded compatibility coverage.
    let ngspice_reference: [(f64, f64, f64); 8] = [
        (1.0e2, -3.83394e-1, -7.85629e-7),
        (1.0e3, -3.83394e-1, 4.404913e-6),
        (1.0e4, -3.83394e-1, 4.527525e-5),
        (1.0e5, -3.83394e-1, 4.528745e-4),
        (1.0e6, -3.83342e-1, 4.528163e-3),
        (1.0e7, -3.78249e-1, 4.469528e-2),
        (1.0e8, -1.59138e-1, 1.947314e-1),
        (1.0e9, 7.084906e-3, 3.307193e-2),
    ];
    let freqs = ngspice_reference
        .iter()
        .map(|(freq, _, _)| *freq)
        .collect::<Vec<_>>();
    let results = engine().run_ac(&netlist, &freqs).expect("AC runs");

    for (result, (freq, re_ref, im_ref)) in results.iter().zip(ngspice_reference) {
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("3"))
            .expect("node 3 in AC result");
        let v = result.voltages[idx];
        let reference_mag = re_ref.hypot(im_ref).max(1.0e-12);
        let re_rel = (v.re - re_ref).abs() / reference_mag;
        let im_rel = (v.im - im_ref).abs() / reference_mag;
        assert!(
            re_rel < 3.0e-5,
            "LEVEL=10 AC real mismatch at {freq:.3e} Hz: rspice={:.9e} ngspice={re_ref:.9e} rel={re_rel:.3e}",
            v.re
        );
        assert!(
            im_rel < 3.0e-5,
            "LEVEL=10 AC imag mismatch at {freq:.3e} Hz: rspice={:.9e} ngspice={im_ref:.9e} rel={im_rel:.3e}",
            v.im
        );
    }

    // Xyce 7.10 regression gold for ACtests/bsim3soi/gain-stagesoi_default.cir.
    // This is intentionally a broad compatibility bound, not the physics pin:
    // exact Xyce high-frequency AC matching will need a separate native Xyce
    // BSIMSOI3 flavor.
    let xyce_reference: [(f64, f64, f64); 4] = [
        (1.0e2, -3.833977e-1, -8.795912e-7),
        (1.0e6, -3.833646e-1, 3.591540e-3),
        (1.0e8, -2.044012e-1, 1.946377e-1),
        (1.0e9, 2.762399e-3, 4.123262e-2),
    ];
    for (freq, re_ref, im_ref) in xyce_reference {
        let result = results
            .iter()
            .find(|result| (result.frequency - freq).abs() <= freq * 1.0e-12)
            .expect("matching frequency");
        let idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("3"))
            .expect("node 3 in AC result");
        let v = result.voltages[idx];
        let reference_mag = re_ref.hypot(im_ref).max(1.0e-12);
        let rel = (v.re - re_ref).hypot(v.im - im_ref) / reference_mag;
        assert!(
            rel < 2.4e-1,
            "LEVEL=10 AC compatibility delta at {freq:.3e} Hz exceeded bound: rspice=({:.9e},{:.9e}) xyce=({re_ref:.9e},{im_ref:.9e}) rel={rel:.3e}",
            v.re,
            v.im
        );
    }
}

#[test]
fn default_pd_eval_at_xyce_ngspice_op_bias_matches_show_m1() {
    let params = HashMap::new();
    let model = B3SoiPdModel::from_params(&params, false, 300.15);
    let sized = B3SoiPdSized::new(&model, &default_pd_geometry(), 300.15).expect("sized model");
    let consts = pd_model_consts(&model);
    let op = eval::eval_dc(
        &sized,
        &consts,
        B3SoiPdBias {
            vbs: 3.563028966782028e-2,
            vgs: 1.44,
            vds: 4.281330041254987,
            ves: 0.0,
            vps: 0.0,
            ..Default::default()
        },
        1.0,
    );

    assert_rel("ids", op.ids, 2.87468e-5, 2.0e-5);
    assert_rel("gm", op.gm, 1.38003e-4, 2.0e-5);
    assert_rel("gds", op.gds, 1.00837e-6, 2.0e-5);
    assert_rel("gmb", op.gmbs, 6.49865e-5, 2.0e-5);
    assert_rel("vth", op.von, 1.0875, 2.0e-5);
    assert_rel("vdsat", op.vdsat, 2.35915e-1, 2.0e-5);

    let charge = eval::eval(
        &sized,
        &consts,
        B3SoiPdBias {
            vbs: 3.563028966782028e-2,
            vgs: 1.44,
            vds: 4.281330041254987,
            ves: 0.0,
            vps: 0.0,
            ..Default::default()
        },
        1.0,
        true,
    )
    .charge
    .expect("charge state");
    // ngspice-46 LEVEL=57 `debug=-1` exposes B3SOIPDcbgb directly at this
    // operating-point bias.
    assert_rel("cbg", charge.gcbgb, -3.266521635578415e-15, 2.0e-5);
}

#[test]
fn xyce_level10_default_gain_stage_matches_xyce_ngspice_dc_op() {
    let netlist = Netlist::parse(xyce_level10_default_gain_stage()).expect("deck parses");
    let (op, report) = engine()
        .run_dc_op_with_report(&netlist)
        .expect("DC OP runs");

    let voltage = |name: &str| {
        op.try_voltage_named(name)
            .unwrap_or_else(|| panic!("missing node {name}"))
    };
    let branch = |name: &str| {
        op.branch_current_named(name)
            .unwrap_or_else(|| panic!("missing branch {name}"))
    };
    // Xyce 7.10 LEVEL=10 SOIMOD=0 and ngspice-46 LEVEL=57 agree on this
    // operating point. The internal body node name is RSpice's builder-owned
    // floating-body node for M1.
    assert_rel("V(3)", voltage("3"), 4.281330e0, 2.0e-6);
    assert_rel(
        "V(M1.__body.internal)",
        voltage("M1.__body.internal"),
        3.563029e-2,
        2.0e-5,
    );
    assert_rel("I(VDD1)", branch("vdd1"), -2.87468e-5, 2.0e-5);

    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("m1 OP entry");
    assert_eq!(entry.device_kind, "B3SOIPD");
    assert_eq!(entry.region, Some("saturation"));
    let param = |name: &str| {
        entry
            .params
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
            .unwrap_or_else(|| panic!("missing OP param {name}"))
    };

    // ngspice-46 `show m1` for the equivalent LEVEL=57 deck.
    assert_rel("ids", param("id"), 2.87468e-5, 2.0e-5);
    assert_rel("gm", param("gm"), 1.38003e-4, 2.0e-5);
    assert_rel("gds", param("gds"), 1.00837e-6, 2.0e-5);
    assert_rel("gmb", param("gmb"), 6.49865e-5, 2.0e-5);
    assert_rel("vth", param("vth"), 1.0875, 2.0e-5);
    assert_rel("vdsat", param("vdsat"), 2.35915e-1, 2.0e-5);
}

// ---------------------------------------------------------------------------
// `.OPTIONS BYPASS`
//
// Bypass answers a Newton iterate from a device's frozen linearization. The
// only thing that makes it shippable is that a converged answer does not move,
// so every case below runs the same deck twice and compares. An agreement test
// on its own would also pass if the option did nothing at all, so each one also
// asserts on the count of evaluations actually skipped.
// ---------------------------------------------------------------------------

fn bypass_engine(reltol: Value, abstol: Value) -> Engine {
    Engine::new(SimulationConfig {
        bypass_config: rspice_core::engine::BypassConfig {
            enabled: true,
            reltol,
            abstol,
        },
        ..SimulationConfig::default()
    })
}

fn b3soidd_p1_model_card() -> &'static str {
    include_str!("../../../../tests/ngspice/bsim3soidd/pmosdd.mod")
}

/// A B3SOIDD inverter chain driven through its switching region: enough
/// devices, and enough of the waveform spent quiescent, for bypass to have
/// something to skip.
fn b3soidd_inverter_chain_deck(vin: &str) -> String {
    format!(
        "* B3SOIDD inverter chain\n\
         vdd dd 0 dc 2.5\n\
         vss ss 0 dc 0\n\
         ve e 0 dc 1.25\n\
         vin in 0 {vin}\n\
         mp1 na in dd e p1 w=20u l=0.25u\n\
         mn1 na in ss e n1 w=10u l=0.25u\n\
         mp2 nb na dd e p1 w=20u l=0.25u\n\
         mn2 nb na ss e n1 w=10u l=0.25u\n\
         mp3 out nb dd e p1 w=20u l=0.25u\n\
         mn3 out nb ss e n1 w=10u l=0.25u\n\
         cl out ss 20f\n\
         .option gmin=1e-20 itl1=200 itl4=50\n\
         {}\n\
         {}\n\
         .end\n",
        b3soidd_n1_model_card(),
        b3soidd_p1_model_card(),
    )
}

fn final_voltage(result: &rspice_core::engine::TransientResult, index: usize) -> Value {
    *result.voltages[index].last().expect("a sample")
}

#[test]
fn bypass_skips_evaluations_without_moving_the_transient_answer() {
    let deck = b3soidd_inverter_chain_deck("pulse(0 2.5 1n 0.4n 0.4n 4n 8n)");
    let netlist = Netlist::parse(&deck).expect("deck parses");

    let off = engine();
    let baseline = off
        .run_tran(&netlist, 16.0e-9, 2.0e-11)
        .expect("bypass-off transient runs");
    assert_eq!(
        off.convergence_quality().bypassed_device_evaluations,
        0,
        "the default configuration must not bypass anything"
    );

    let on = bypass_engine(1.0e-3, 1.0e-6);
    let bypassed = on
        .run_tran(&netlist, 16.0e-9, 2.0e-11)
        .expect("bypass-on transient runs");

    let skipped = on.convergence_quality().bypassed_device_evaluations;
    assert!(
        skipped > 0,
        "bypass must actually skip evaluations, otherwise the agreement below proves nothing"
    );

    assert_eq!(
        baseline.time.len(),
        bypassed.time.len(),
        "bypass must not change the accepted timestep count ({skipped} evaluations skipped)"
    );
    for (index, name) in baseline.node_names.iter().enumerate() {
        let reference = final_voltage(&baseline, index);
        let actual = final_voltage(&bypassed, index);
        // Bypass reuses an evaluation whose bias moved by less than its 1e-3
        // RELTOL, so it may move the answer by that much. A floating body
        // (gmin=1e-20 here) keeps whatever each skipped evaluation left out
        // of its charge for the rest of the run: MN1's body ends 1.16e-4 V
        // off under the trapezoidal default and 4.7e-6 V off under TrapGear.
        // A driven node does not accumulate it and is held ten times
        // tighter. ngspice-46 is no oracle here: with bypass off it fails
        // this deck at the initial timepoint.
        let reltol = if name.contains(".__body") {
            1.0e-3
        } else {
            1.0e-4
        };
        let tol = reltol * reference.abs().max(1.0) + 1.0e-6;
        assert!(
            (actual - reference).abs() < tol,
            "bypass moved v({name}): off={reference:.9e} on={actual:.9e} tol={tol:.3e}"
        );
    }
}

#[test]
fn bypass_leaves_the_operating_point_untouched() {
    // The frozen restamp is ngspice's transient branch (line755); the operating
    // point takes line850 and is deliberately out of scope. Its answer must be
    // bit-identical with the option on, and nothing may be skipped.
    let deck = b3soidd_inverter_chain_deck("dc 0");
    let netlist = Netlist::parse(&deck).expect("deck parses");

    let baseline = engine().run_dc_op(&netlist).expect("bypass-off OP runs");
    let on = bypass_engine(1.0e-3, 1.0e-6);
    let bypassed = on.run_dc_op(&netlist).expect("bypass-on OP runs");

    assert_eq!(
        on.convergence_quality().bypassed_device_evaluations,
        0,
        "the operating point must not bypass"
    );
    for (index, name) in baseline.node_names.iter().enumerate() {
        assert_eq!(
            baseline.node_voltages[index], bypassed.node_voltages[index],
            "bypass moved the operating point at v({name})"
        );
    }
}

#[test]
fn a_device_parked_at_vds_zero_converges_the_same_either_way() {
    // The B3SOIDD charge partition (`dxpart` 0.4/0.6, b3soiddld.c:3720/3770)
    // and the mode select behind it are discontinuous at vds = 0, and the
    // partition multiplies `ag0`. The port's original rationale for bypass was
    // that freezing a device parked there is what lets Newton contract. It is
    // not: ngspice ships `CKTbypass = 0` (cktinit.c:54) and converges this case
    // anyway. What is left is measurable and pinned here - the boundary is
    // reached with the same answer whether or not the option is on.
    let deck = format!(
        "* B3SOIDD held at the vds = 0 mode boundary\n\
         vd d 0 dc 1.25\n\
         vs s 0 dc 1.25\n\
         vg g 0 pulse(0 2.5 1n 1n 1n 4n 10n)\n\
         ve e 0 dc 1.25\n\
         m1 d g s e n1 w=10u l=0.25u\n\
         cd d 0 10f\n\
         .option gmin=1e-20 itl1=200 itl4=50\n\
         {}\n\
         .end\n",
        b3soidd_n1_model_card()
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");

    let off = engine();
    let baseline = off
        .run_tran(&netlist, 12.0e-9, 2.0e-11)
        .expect("the vds = 0 case must converge with bypass off");
    // Timestep cuts, not operating-point Jacobian assemblies: this transient
    // comparison is about a boundary-timepoint retry and a device
    // limit-cycling there would show up as rejected steps.
    let off_cuts = off.convergence_quality().timestep_reductions;

    let on = bypass_engine(1.0e-3, 1.0e-6);
    let bypassed = on
        .run_tran(&netlist, 12.0e-9, 2.0e-11)
        .expect("the vds = 0 case must converge with bypass on");
    let quality = on.convergence_quality();
    assert!(
        quality.bypassed_device_evaluations > 0,
        "the boundary case must exercise the hook for this comparison to mean anything"
    );

    assert_eq!(
        (baseline.time.len(), off_cuts),
        (bypassed.time.len(), quality.timestep_reductions),
        "bypass changed the convergence effort at vds = 0 ({} evaluations skipped)",
        quality.bypassed_device_evaluations
    );
    for (index, name) in baseline.node_names.iter().enumerate() {
        let reference = final_voltage(&baseline, index);
        let actual = final_voltage(&bypassed, index);
        let tol = 1.0e-4 * reference.abs().max(1.0) + 1.0e-6;
        assert!(
            (actual - reference).abs() < tol,
            "bypass moved v({name}) at the vds = 0 boundary: \
             off={reference:.9e} on={actual:.9e} tol={tol:.3e}"
        );
    }
}

#[test]
fn the_bypass_bounds_reach_the_devices_through_the_deck() {
    // A bound stated in the deck and nowhere else has to change how much gets
    // skipped, or the two keys the Solver page writes are decorative.
    let base = b3soidd_inverter_chain_deck("pulse(0 2.5 1n 0.4n 0.4n 4n 8n)");
    let with_bounds = |bounds: &str| {
        base.replace(
            ".option gmin=1e-20 itl1=200 itl4=50",
            &format!(".option gmin=1e-20 itl1=200 itl4=50\n.option bypass {bounds}"),
        )
    };

    let run = |source: &str| {
        let netlist = Netlist::parse(source).expect("deck parses");
        let engine = engine();
        engine
            .run_tran(&netlist, 16.0e-9, 2.0e-11)
            .expect("transient runs");
        engine.convergence_quality().bypassed_device_evaluations
    };

    let tight = run(&with_bounds("bypassreltol=1e-12 bypassabstol=1e-15"));
    let loose = run(&with_bounds("bypassreltol=1e-2 bypassabstol=1e-4"));
    assert!(
        loose > tight,
        "a looser bound must skip more: tight={tight}, loose={loose}"
    );
}

/// Cross-coupled BSIMSOI pair with two stable DC operating points. Which one
/// the solver reports is exactly what the `OFF` instance keyword is there to
/// decide: b3soipdld.c:376, b3soifdld.c:377 and b3soiddld.c:407 all take the
/// `delTemp = vps = vbs = vgs = vds = ves = 0` MODEINITJCT arm for a marked
/// instance in every compatibility mode.
fn b3soi_bistable_deck(level: i32, geometry: &str, vdd: &str, load: &str, off: &str) -> String {
    let annotate = |instance: &str| if instance == off { " OFF" } else { "" };
    format!(
        "* cross-coupled BSIMSOI bistable steered by the OFF keyword\n\
         vdd vdd 0 dc {vdd}\n\
         r1 vdd d1 {load}\n\
         r2 vdd d2 {load}\n\
         m1 d1 d2 0 0 soin {geometry}{}\n\
         m2 d2 d1 0 0 soin {geometry}{}\n\
         .model soin nmos level={level}\n\
         .options rspice_dialect=ngspice\n\
         .op\n\
         .end\n",
        annotate("m1"),
        annotate("m2")
    )
}

fn b3soi_dc_node_voltage(deck: &str, node: &str) -> f64 {
    let netlist = Netlist::parse(deck).expect("BSIMSOI bistable deck parses");
    let result = engine()
        .run_dc_op(&netlist)
        .expect("BSIMSOI bistable operating point converges");
    result
        .try_voltage_named(node)
        .unwrap_or_else(|| panic!("missing voltage for node {node}"))
}

#[test]
fn b3soipd_off_keyword_selects_the_bistable_operating_point_branch() {
    // ngspice-46 (LEVEL=57) on these decks: unmarked both drains settle on the
    // symmetric root at 1.039797 V; marking m1 OFF cuts it off and pulls d1 to
    // 1.200000 V with d2 at 3.391717e-2 V; marking m2 OFF is the exact mirror.
    // A simulator that drops the keyword returns the symmetric root all three
    // times, so the mirrored pair is the whole content of the test.
    let deck = |off: &str| b3soi_bistable_deck(57, "w=50u l=0.25u", "1.2", "100k", off);

    let symmetric = b3soi_dc_node_voltage(&deck(""), "d1");
    assert!(
        (symmetric - 1.039_797).abs() < 1.0e-5,
        "unmarked symmetric root moved: {symmetric}"
    );

    let m1_off_d1 = b3soi_dc_node_voltage(&deck("m1"), "d1");
    let m1_off_d2 = b3soi_dc_node_voltage(&deck("m1"), "d2");
    let m2_off_d1 = b3soi_dc_node_voltage(&deck("m2"), "d1");
    let m2_off_d2 = b3soi_dc_node_voltage(&deck("m2"), "d2");

    for (label, got, expected) in [
        ("m1 OFF d1", m1_off_d1, 1.200_000),
        ("m1 OFF d2", m1_off_d2, 3.391_717e-2),
        ("m2 OFF d1", m2_off_d1, 3.391_717e-2),
        ("m2 OFF d2", m2_off_d2, 1.200_000),
    ] {
        assert!(
            (got - expected).abs() < 1.0e-5,
            "{label}: rspice={got} ngspice={expected}"
        );
    }

    // Opposite branches, not merely two values near a reference: a regression
    // back to the symmetric root would otherwise have to be caught by tolerance
    // alone.
    assert!(
        m1_off_d1 - m1_off_d2 > 1.0 && m2_off_d2 - m2_off_d1 > 1.0,
        "each marking must cut its own device off: m1 OFF ({m1_off_d1}, {m1_off_d2}), \
         m2 OFF ({m2_off_d1}, {m2_off_d2})"
    );
}

#[test]
fn b3soifd_and_b3soidd_off_keyword_select_the_bistable_branch_too() {
    // The FD and DD ports carry the same MODEINITJCT arm as PD, so the keyword
    // has to reach them as well. No pinned oracle here: ngspice-46's own FD and
    // DD operating points do not leave the symmetric root on these decks even
    // though their loads contain the arm, so only the branch itself is
    // asserted, not the rail voltages.
    for (label, level, geometry, vdd, load) in [
        ("B3SOIFD", 55, "w=50u l=0.25u", "1.2", "10meg"),
        ("B3SOIDD", 56, "w=10u l=1u", "1.8", "10k"),
    ] {
        let deck = |off: &str| b3soi_bistable_deck(level, geometry, vdd, load, off);
        let supply: f64 = vdd.parse().expect("supply parses");

        let symmetric_d1 = b3soi_dc_node_voltage(&deck(""), "d1");
        let symmetric_d2 = b3soi_dc_node_voltage(&deck(""), "d2");
        assert!(
            (symmetric_d1 - symmetric_d2).abs() < 1.0e-2,
            "{label} unmarked deck must sit on the symmetric root: \
             ({symmetric_d1}, {symmetric_d2})"
        );

        let m1_off_d1 = b3soi_dc_node_voltage(&deck("m1"), "d1");
        let m1_off_d2 = b3soi_dc_node_voltage(&deck("m1"), "d2");
        let m2_off_d1 = b3soi_dc_node_voltage(&deck("m2"), "d1");
        let m2_off_d2 = b3soi_dc_node_voltage(&deck("m2"), "d2");

        assert!(
            (m1_off_d1 - supply).abs() < 1.0e-3 && (m2_off_d2 - supply).abs() < 1.0e-3,
            "{label}: the marked device must cut off and float its drain to the rail: \
             m1 OFF ({m1_off_d1}, {m1_off_d2}), m2 OFF ({m2_off_d1}, {m2_off_d2})"
        );
        assert!(
            m1_off_d1 - m1_off_d2 > 0.3 && m2_off_d2 - m2_off_d1 > 0.3,
            "{label}: each marking must select the opposite branch: \
             m1 OFF ({m1_off_d1}, {m1_off_d2}), m2 OFF ({m2_off_d1}, {m2_off_d2})"
        );
        assert!(
            (m1_off_d2 - m2_off_d1).abs() < 1.0e-9,
            "{label}: the two markings must be exact mirrors: \
             {m1_off_d2} vs {m2_off_d1}"
        );
    }
}

#[test]
fn xyce_level10_pd_body_junction_keeps_short_channel_neutral_body_recombination() {
    // At L = 0.258u, 1 - arfabjt = 8.3e-3. BSIMSOI3 (Xyce 7.10, ngspice-46's
    // B4SOI at level 10) keeps Ibs3/Ibd3 there: with the body 0.72 V forward
    // of both junctions, I(vb) = 3.49681e-8 A in both. PD 2.2 zeroes the
    // term below 1e-2 and leaves only recombination, 4.04e-11 A.
    let deck = r#"* BSIMSOI3 floating-body junction at short L
vs s 0 4
vd d 0 4
vg g 0 0
ve e 0 0
vb b 0 3.28
m1 d g s e b p1 l=0.258u w=19.585u
.model p1 pmos level=10 soimod=0
.op
.end
"#;
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = engine().run_dc_op(&netlist).expect("op converges");
    let branch = result
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("vb"))
        .expect("vb branch");
    let body_current = result.branch_currents[branch];
    assert!(
        (body_current - 3.49681e-8).abs() <= 1.0e-3 * 3.49681e-8,
        "I(vb) = {body_current:e}, BSIMSOI3 3.49681e-8"
    );
}

/// Without the generated BSIM-SOI builtin a B4SOI card is refused by name,
/// never run on the native BSIM3-SOI equations: on the CMC BSIM-SOI 4.4 QA
/// card those give a drain current 9x low.
#[cfg(not(feature = "veriloga-model-bsimsoi-va"))]
#[test]
fn a_b4soi_card_is_refused_rather_than_run_on_bsim3soi_without_the_builtin() {
    for (spice_dialect, model_selector, version) in [
        (
            rspice_core::SpiceDialect::Ngspice,
            "LEVEL=10",
            "VERSION 4.4, ngspice's default",
        ),
        (
            rspice_core::SpiceDialect::Ngspice,
            "LEVEL=58",
            "VERSION 4.4, ngspice's default",
        ),
        (
            rspice_core::SpiceDialect::BestAvailable,
            "LEVEL=10 VERSION=4.4",
            "VERSION=4.4",
        ),
    ] {
        let netlist = Netlist::parse(&format!(
            "B4SOI refusal
VD d 0 1
VG g 0 .8
M1 d g 0 0 NSOI W=4u L=1u
             .MODEL NSOI NMOS {model_selector}
.OP
.END
"
        ))
        .expect("B4SOI refusal fixture parses");
        let error = Engine::new(SimulationConfig {
            spice_dialect,
            ..SimulationConfig::default()
        })
        .build_circuit(&netlist)
        .expect_err("a B4SOI card must not run on BSIM3-SOI")
        .to_string();
        assert!(
            error.contains("B4SOI")
                && error.contains(version)
                && error.contains("veriloga-model-bsimsoi-va"),
            "{model_selector} under {spice_dialect:?}: {error}"
        );
    }
    let native = Netlist::parse(
        "BSIM3-SOI card
VD d 0 1
VG g 0 .8
M1 d g 0 0 NSOI W=4u L=1u
         .MODEL NSOI NMOS LEVEL=10 VERSION=3.2
.OP
.END
",
    )
    .expect("BSIM3-SOI fixture parses");
    engine()
        .build_circuit(&native)
        .expect("a VERSION=3.2 LEVEL=10 card stays on native BSIM3-SOI");
}
