//! Which `.model` spelling reaches which generated Verilog-A device.
//!
//! Routing is what a deck actually selects, so these cases are written against
//! the public build and report surface only. The suite names generated models
//! that only the complete catalog supplies, so it gates on the full
//! `veriloga-builtins` rather than the registry-only `veriloga-builtins-base`.

#![cfg(feature = "veriloga-builtins")]

use rspice_core::device::veriloga_builtins::builtins;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

fn has_builtin(expected: &str) -> bool {
    builtins::builtin_names()
        .iter()
        .any(|name| name.eq_ignore_ascii_case(expected))
}

fn build(deck: &str) -> rspice_core::CircuitData {
    let netlist = Netlist::parse(deck).expect("deck parses");
    Engine::new(SimulationConfig::default())
        .build_circuit(&netlist)
        .expect("circuit builds")
}

/// A routed instance reports exactly once, under the family label of whichever
/// implementation owns it. That label is what separates a generated device from
/// a native evaluator standing in for the same card.
fn routed_device_kind(circuit: &rspice_core::CircuitData, instance: &str) -> String {
    let entries = circuit
        .device_op_report()
        .entries
        .into_iter()
        .filter(|entry| entry.name.eq_ignore_ascii_case(instance))
        .collect::<Vec<_>>();
    assert_eq!(
        entries.len(),
        1,
        "{instance} must produce exactly one operating-point report"
    );
    entries[0].device_kind.to_ascii_uppercase()
}

#[test]
fn diode_level_2002_routes_to_generated_diode_cmc() {
    if !has_builtin("DIODE_CMC") {
        eprintln!("CMC diode builtin not present; skipping generated model routing test");
        return;
    }

    let circuit = build(
        r#"
v1 a 0 dc 0
d1 a 0 dcmc area=2
.model dcmc d level=2002
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert!(
        circuit.diode_terminal_nodes("d1").is_none(),
        "CMC diode model should not also instantiate the native diode evaluator"
    );
    assert_eq!(
        circuit.device_count(),
        2,
        "device count should include the voltage source and routed generated diode"
    );
}

#[test]
fn generated_non_dgsb_ports_keep_canonical_current_names_without_truncation() {
    if !has_builtin("bsimsoi__18c250bc") || !has_builtin("mosvar") {
        eprintln!("BSIM-SOI/MOSVAR builtins not present; skipping terminal metadata test");
        return;
    }

    let bsimsoi = build(
        r#"
m1 d g s e p b t nsoi
.model nsoi bsimsoi
.op
.end
"#,
    );
    let m1 = bsimsoi
        .device_op_report()
        .entries
        .into_iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("generated seven-terminal BSIM-SOI report exists");
    assert_eq!(
        m1.params.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        ["id", "ig", "is", "ie", "ip", "ib", "it"],
        "all canonical d/g/s/e/p/b/t terminal currents must be retained"
    );

    let mosvar = build(
        r#"
mvar g bi b vm
.model vm nmos level=1000
.op
.end
"#,
    );
    let mvar = mosvar
        .device_op_report()
        .entries
        .into_iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("mvar"))
        .expect("generated MOSVAR report exists");
    assert_eq!(
        mvar.params
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>(),
        ["ig", "ibi", "ib"],
        "MOSVAR g/bi/b ports must not be relabeled as positional d/g/s"
    );
}

#[test]
fn bjt_hicum_l0_model_type_routes_to_generated_hicum_l0() {
    if !has_builtin("hicumL0va") {
        eprintln!("HICUM/L0 builtin not present; skipping generated model routing test");
        return;
    }

    let circuit = build(
        r#"
v1 c 0 dc 0
q1 c b e qh area=1
.model qh hicuml0va
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "q1"),
        "HICUML0VA",
        "HICUM model should not also instantiate the native BJT evaluator"
    );
}

#[test]
fn mos_model_type_bsimbulk_routes_to_generated_bsimbulk() {
    if !has_builtin("bsimbulk") {
        eprintln!("BSIM-BULK builtin not present; skipping generated model routing test");
        return;
    }

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s b nbulk w=1u l=1u
.model nbulk bsimbulk
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "BSIMBULK",
        "BSIM-BULK model should not also instantiate the native MOS evaluator"
    );
}

#[test]
fn mos_ekv26_level_260_routes_to_generated_ekv26() {
    assert!(
        has_builtin("ekv_va"),
        "commercial-ready EKV2.6 source should be generated as ekv_va"
    );

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s b ekvmod w=1u l=1u
.model ekvmod nmos level=260 vto=0.5 kp=100u
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "EKV_VA",
        "EKV2.6 LEVEL=260 should report once, as the generated ekv_va"
    );
}

// EKV3 302.00 by its own type name takes a card at the source's defaults. A
// MOS LEVEL=301 card reaches the same module with Xyce's defaults; without a
// card the generated device is reachable only by bare `X` instantiation, which
// refuses model-scope parameters.
#[test]
fn mos_ekv3_model_type_routes_to_generated_ekv3_and_takes_a_card() {
    assert!(
        has_builtin("ekv3_rf"),
        "EKV3 302.00 should be generated as ekv3_rf"
    );

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s b ekv3mod w=150n l=150n nf=1
.model ekv3mod ekv3_rf vto=400m gamma=300m kp=390u cox=8.58m
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "EKV3_RF",
        "an EKV3 card must not also instantiate the native MOS evaluator"
    );
}

// The bare module name on an `X` line reaches the same device, at its declared
// defaults. Both routes exist and neither substitutes for the other: this one
// carries no model card, the one above cannot be spelled without a `.model`.
#[test]
fn mos_ekv3_instantiates_by_module_name_on_an_x_line() {
    assert_eq!(builtins::node_count("ekv3_rf"), Some(4));

    let circuit = build(
        r#"
v1 d 0 dc 0
x1 d g s b ekv3_rf
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    for internal in ["di", "si", "gi", "bi", "bdi", "bsi", "noi"] {
        assert!(
            circuit
                .get_node_by_name(&format!("x1.__{internal}.internal"))
                .is_some(),
            "the RF-mode module must bring up its internal node '{internal}'"
        );
    }
}

// LEVEL=70 is the only selector that reaches the generated BSIM-SOI 4.6.1
// artifact; 55/56/57 are RSpice's native per-family selectors and must keep
// their native front even in a build that compiles the generated one.
#[test]
fn mos_bsimsoi_legacy_levels_stay_on_the_native_evaluator() {
    assert!(
        has_builtin("bsimsoi_va"),
        "commercial-ready BSIM-SOI 4.6.1 source should be generated as bsimsoi_va"
    );

    // LEVEL=55 is ngspice's BSIM3-SOI FD; the Best dialect runs it on EKV 2.6.
    let ngspice = Engine::new(
        SimulationConfig::default().with_spice_dialect(rspice_core::engine::SpiceDialect::Ngspice),
    );
    for (level, native_kind) in [(55, "B3SOIFD"), (56, "B3SOIDD")] {
        let netlist = Netlist::parse(&format!(
            r#"
v1 d 0 dc 0
m1 d g s e nbsimsoi w=1u l=1u
.model nbsimsoi nmos level={level}
.op
.end
"#
        ))
        .expect("deck parses");
        let circuit = ngspice.build_circuit(&netlist).expect("circuit builds");

        assert!(
            !circuit.has_generated_veriloga_devices(),
            "legacy BSIM-SOI LEVEL={level} must not select the generated 4.6.1 artifact"
        );
        assert_eq!(
            routed_device_kind(&circuit, "m1"),
            native_kind,
            "legacy BSIM-SOI LEVEL={level} must stay on its native BSIM3-SOI family"
        );
    }
}

#[test]
fn mos_bsimcmg_binned_levels_route_by_l_and_nfin_to_generated_bsimcmg() {
    assert!(
        has_builtin("bsimcmg_va"),
        "commercial-ready BSIM-CMG source should be generated as bsimcmg_va"
    );

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s b nmos1 tfin=15n l=30n nfin=10 nrs=1 nrd=1
.model nmos1.1 nmos level=107 version=112.1 lmin=0 lmax=29n nfinmin=1 nfinmax=4 type=1
.model nmos1.2 nmos level=107 version=112.1 lmin=29n lmax=35n nfinmin=5 nfinmax=100 type=1
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "BSIMCMG_VA",
        "BSIM-CMG 112 binned LEVEL=107 VERSION=112.1 should not also instantiate a native MOS evaluator"
    );
}

#[test]
fn bjt_vbic13_4t_model_type_ground_pads_the_absent_substrate_terminal() {
    assert!(
        has_builtin("vbic13_4t"),
        "commercial-ready VBIC source should be generated as vbic13_4t"
    );

    let circuit = build(
        r#"
v1 c 0 dc 0
q1 c b e qv area=1
.model qv vbic13_4t
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "q1"),
        "VBIC13_4T",
        "generated VBIC should not also instantiate the native BJT evaluator"
    );
}

#[test]
fn generated_model_compatibility_metadata_does_not_hide_unknown_or_canonical_params() {
    let bsimcmg = Netlist::parse(
        r#"
v1 d 0 dc 0
m1 d g s b nmos1 tfin=15n l=30n nfin=10 nrs=1 nrd=1
.model nmos1.1 nmos level=107 version=112.1 lmin=0 lmax=29n nfinmin=1 nfinmax=4 type=1
.model nmos1.2 nmos level=107 version=112.1 lmin=29n lmax=35n nfinmin=5 nfinmax=100 type=1 not_a_parameter=1
.op
.end
"#,
    )
    .expect("BSIM-CMG typo fixture parses");
    let bsimcmg_error = Engine::new(SimulationConfig::default())
        .build_circuit(&bsimcmg)
        .expect_err("selected-bin unknown parameter must fail generated validation");
    assert!(
        bsimcmg_error.to_string().contains("NOT_A_PARAMETER"),
        "unexpected BSIM-CMG routing error: {bsimcmg_error}"
    );

    let r2 = Netlist::parse(
        r#"
v1 a 0 dc 0
r1 a 0 rmod
.model rmod r2_cmc lmin=-1
.op
.end
"#,
    )
    .expect("R2 CMC range fixture parses");
    let r2_error = Engine::new(SimulationConfig::default())
        .build_circuit(&r2)
        .expect_err("canonical R2 LMIN range validation must remain active");
    assert!(
        r2_error.to_string().to_ascii_lowercase().contains("lmin"),
        "ordinary generated targets must still receive canonical LMIN: {r2_error}"
    );
}

// The three-terminal VBIC artifacts have no `.model` type of their own —
// `.model x vbic13` selects the four-terminal module — so a deck reaches them
// by a Q card with LEVEL=11 or by instantiating the module by name, as here.
#[test]
fn bjt_vbic13_three_terminal_and_external_thermal_variants_instantiate_by_module_name() {
    assert_eq!(builtins::node_count("vbic13"), Some(3));
    assert_eq!(builtins::node_count("vbic13_3t_et"), Some(4));

    let internal_thermal = build(
        r#"
v1 c 0 dc 0
x1 c b e vbic13
.op
.end
"#,
    );
    assert!(internal_thermal.has_generated_veriloga_devices());
    assert!(
        internal_thermal
            .get_node_by_name("x1.__dt.internal")
            .is_some(),
        "three-terminal vbic13 must use the generated internal thermal state"
    );

    let external_thermal = build(
        r#"
v1 c 0 dc 0
rth thermal 0 1k
x1 c b e thermal vbic13_3t_et
.op
.end
"#,
    );
    assert!(external_thermal.has_generated_veriloga_devices());
    assert!(external_thermal.get_node_by_name("thermal").is_some());
    assert!(
        external_thermal
            .get_node_by_name("x1.__dt.internal")
            .is_none(),
        "fourth vbic13_3t_et node must bind generated external dt, not create a substrate or hidden thermal node"
    );
}

// With the whole generated catalog compiled in, a LEVEL=11 card in the
// default dialect runs on the generated VBIC 1.3: vbic13, or vbic13_3t_et
// when its fourth node is thermal. These two guard that it solves at zero
// bias and keeps its NPN polarity forward biased.
#[test]
fn bjt_vbic_level_11_zero_bias_operating_points_converge() {
    for transistor in ["q1 c b e qv", "q1 c b e thermal qv"] {
        let deck = format!(
            r#"
vc c 0 dc 0
vb b 0 dc 0
ve e 0 dc 0
rth thermal 0 1k
{transistor}
.model qv npn level=11
.op
.end
"#
        );
        let netlist = Netlist::parse(&deck).expect("zero-bias VBIC deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{transistor} zero-bias operating point: {error}"));
        assert!(
            result
                .node_voltages
                .iter()
                .all(|voltage| voltage.is_finite()),
            "{transistor} zero-bias operating point must be finite"
        );
    }
}

#[test]
fn bjt_vbic_level_11_forward_bias_preserves_npn_polarity() {
    for transistor in ["q1 c b e qv", "q1 c b e thermal qv"] {
        let deck = format!(
            r#"
vcc supply 0 dc 5
rc supply c 1k
vb b 0 dc 0.7
ve e 0 dc 0
rth thermal 0 1k
{transistor}
.model qv npn level=11
.op
.end
"#
        );
        let netlist = Netlist::parse(&deck).expect("forward-biased VBIC deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{transistor} forward-biased operating point: {error}"));
        let collector = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("c"))
            .map(|index| result.node_voltages[index])
            .expect("collector node");
        assert!(
            collector.is_finite() && (0.0..4.999).contains(&collector),
            "{transistor} must draw forward collector current, got V(c)={collector}"
        );
    }
}

#[test]
fn bjt_explicit_vbic13_4t_model_type_routes_to_generated_vbic13() {
    assert!(
        has_builtin("vbic13_4t"),
        "commercial-ready VBIC source should be generated as vbic13_4t"
    );

    let circuit = build(
        r#"
v1 c 0 dc 0
q1 c b e s qv area=1
.model qv vbic13_4t
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "q1"),
        "VBIC13_4T",
        "explicit vbic13_4t model type should not also instantiate the native BJT evaluator"
    );
}

#[test]
fn mos_compact_angelov_routes_to_generated_three_terminal_model() {
    assert!(
        has_builtin("angelov"),
        "commercial-ready Angelov source should be generated as angelov"
    );

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s angelov_mod
.model angelov_mod angelov
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "ANGELOV",
        "Angelov three-terminal model should not also instantiate the native MOS evaluator"
    );
}

#[test]
fn mos_extended_angelov_gan_routes_to_generated_five_terminal_model() {
    assert!(
        has_builtin("angelov_gan"),
        "commercial-ready Angelov-GaN source should be generated as angelov_gan"
    );

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s t rf angelov_gan_mod
.model angelov_gan_mod angelov_gan
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "ANGELOV_GAN",
        "Angelov-GaN five-terminal model should not also instantiate the native MOS evaluator"
    );
}

#[test]
fn mos_compact_angelov_gan_routes_with_optional_terminals_grounded() {
    assert!(
        has_builtin("angelov_gan"),
        "commercial-ready Angelov-GaN source should be generated as angelov_gan"
    );

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s angelov_gan_mod
.model angelov_gan_mod angelov_gan
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "ANGELOV_GAN",
        "Angelov-GaN compact model should not also instantiate the native MOS evaluator"
    );
}

#[test]
fn mos_extended_epfl_hemt_routes_to_generated_when_source_is_present() {
    if !has_builtin("EPFL_HEMT_10a") {
        eprintln!("EPFL-HEMT builtin not present; skipping generated model routing test");
        return;
    }

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s b dt epfl_mod
.model epfl_mod epfl_hemt_10a
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "EPFL_HEMT_10A",
        "EPFL-HEMT five-terminal model should not also instantiate the native MOS evaluator"
    );
}

#[test]
fn mos_compact_epfl_hemt_routes_with_body_tied_to_source() {
    if !has_builtin("EPFL_HEMT_10a") {
        eprintln!("EPFL-HEMT builtin not present; skipping generated model routing test");
        return;
    }

    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s epfl_mod
.model epfl_mod epfl_hemt_10a
.op
.end
"#,
    );

    assert!(circuit.has_generated_veriloga_devices());
    assert_eq!(circuit.device_count(), 2);
    assert_eq!(
        routed_device_kind(&circuit, "m1"),
        "EPFL_HEMT_10A",
        "EPFL-HEMT compact model should not also instantiate the native MOS evaluator"
    );
}

#[test]
fn mos_bsim6_level_77_stays_unrouted_without_exact_generated_source() {
    let deck = r#"
v1 d 0 dc 0
m1 d g s b nbulk w=1u l=1u
.model nbulk nmos level=77
.op
.end
"#;
    let netlist = Netlist::parse(deck).expect("deck parses");
    let error = Engine::new(SimulationConfig::default())
        .build_circuit(&netlist)
        .expect_err("BSIM6 LEVEL=77 must not be routed to BSIM-BULK");
    let message = error.to_string();
    assert!(
        message.contains("LEVEL=77"),
        "error should identify the unrouted BSIM6 selector, got {message}"
    );
}

#[test]
fn ordinary_mos_level_1_stays_on_native_mos_evaluator() {
    let circuit = build(
        r#"
v1 d 0 dc 0
m1 d g s b nch w=1u l=1u
.model nch nmos level=1 vto=0.7 kp=100u
.op
.end
"#,
    );

    assert!(!circuit.has_generated_veriloga_devices());
    assert!(
        circuit
            .device_op_report()
            .entries
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case("m1")),
        "ordinary LEVEL=1 MOS should continue to use the native evaluator"
    );
}
