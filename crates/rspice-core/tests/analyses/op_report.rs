//! Per-device operating-point report: device bias and small-signal values
//! surfaced after a DC solve.

use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

#[test]
fn mosfet_report_carries_bias_and_small_signal_values() {
    // NMOS in saturation: VGS = 2V (VTO = 1), VDS = 5V > VGS - VTO.
    let deck = "\
* mosfet op report
vdd d 0 dc 5
vg g 0 dc 2
m1 d g 0 0 nmod w=10u l=1u
.model nmod NMOS (LEVEL=1 VTO=1 KP=100u LAMBDA=0)
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let (_, report) = engine
        .run_dc_op_with_report(&netlist)
        .expect("operating point solves");

    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("m1 present in OP report");
    assert_eq!(entry.device_kind, "MOSFET");
    assert_eq!(entry.region, Some("saturation"));

    let get = |key: &str| {
        entry
            .params
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
            .unwrap_or_else(|| panic!("{key} missing from MOSFET OP entry"))
    };

    // Level-1 closed form: Id = KP/2 * W/L * (Vgs - Vth)^2 = 50u*10*(1)^2.
    let id = get("id");
    assert!(
        (id - 500e-6).abs() / 500e-6 < 1e-3,
        "saturation current: got {id}"
    );
    let gm = get("gm");
    // gm = KP * W/L * (Vgs - Vth) = 1m
    assert!(
        (gm - 1e-3).abs() / 1e-3 < 1e-3,
        "transconductance: got {gm}"
    );
    assert!((get("vgs") - 2.0).abs() < 1e-9);
    assert!((get("vds") - 5.0).abs() < 1e-9);
    assert!((get("vth") - 1.0).abs() < 1e-9);
}

#[test]
fn directly_driven_floating_fets_retain_their_dc_ac_and_noise_bias() {
    let engine = Engine::default();
    for (level, kind, vds, vgs, vto, common) in [
        (1, "NMOS", 1e-9, 1.5, 0.3, 1e3),
        (2, "PMOS", -0.05, -1.5, -0.3, 1e18),
        (3, "NMOS", -0.05, 1.5, 0.3, -1e18),
        (6, "NMOS", 0.05, 1.5, 0.3, 1e18),
        (9, "PMOS", 0.05, -1.5, -0.3, 1e18),
        (1, "NJF", 1e-12, -0.25, -2., 1e3),
        (1, "PJF", 0.1, 0.25, -2., -1e18),
        (2, "NJF", -0.1, -0.25, -2., 1e18),
        (2, "PJF", -1e-12, 0.25, -2., -1e3),
    ] {
        let (name, device, channel) = match kind {
            "NJF" | "PJF" => (
                "J1",
                "J1 d g s m\n.options gmin=0",
                "BETA=1m LAMBDA=.03 IS=0 CGD=.5p CGS=2p",
            ),
            _ if level == 6 => ("M1", "M1 d g s s m W=10u L=1u", "KC=500u KV=1 NV=1"),
            _ => ("M1", "M1 d g s s m W=10u L=1u", "KP=1m"),
        };
        let sample = |bias| {
            let netlist = Netlist::parse(&format!(
                "Floating FET\nV1 d s {vds} AC 1\nV2 s 0 {bias}\nVG s g {}\n\
                 {device}\n.model m {kind}(LEVEL={level} VTO={vto} {channel} KF=1e-20)\n\
                 F1 0 out V1 1\nRout out 0 1 noiseless\n.end\n",
                -vgs
            ))
            .unwrap();
            let (op, report) = engine.run_dc_op_with_report(&netlist).unwrap();
            let fet = report
                .entries
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(name))
                .unwrap();
            let get = |label: &str| fet.params.iter().find(|(k, _)| *k == label).unwrap().1;
            let id = get("id");
            let drive = -op.branch_current_named("V1").unwrap();
            assert!(
                (id / drive - 1.).abs() < 1e-8,
                "{kind}{level}: {id} vs {drive} at {bias}"
            );
            assert_eq!(get("vds_intrinsic"), vds);
            assert_eq!(get("vgs_intrinsic"), vgs);
            assert!((get("power") / (id * vds) - 1.).abs() < 1e-10);
            let ac = engine.run_ac(&netlist, &[1.]).unwrap();
            let v1 = ac[0]
                .branch_names
                .iter()
                .position(|b| b.eq_ignore_ascii_case("V1"))
                .unwrap();
            let noise = engine
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "out",
                    None,
                    "V1",
                    &[1.],
                    300.15,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            [
                id,
                get("gm"),
                get("gds"),
                ac[0].currents[v1].re,
                noise[0].output_noise_density,
            ]
        };
        for (actual, expected) in sample(common).into_iter().zip(sample(0.)) {
            assert!(
                (actual / expected - 1.).abs() < 1e-8,
                "{kind}{level}: {actual} vs {expected}"
            );
        }
    }
}

#[test]
fn diode_report_is_consistent_with_shockley_equation() {
    let deck = "\
* diode op report
v1 in 0 dc 5
r1 in a 1k
d1 a 0 dmod
.model dmod D IS=1e-14 N=1.5
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let (result, report) = engine
        .run_dc_op_with_report(&netlist)
        .expect("operating point solves");

    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("d1"))
        .expect("d1 present in OP report");
    assert_eq!(entry.device_kind, "DIODE");

    let get = |key: &str| {
        entry
            .params
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
            .unwrap()
    };

    // The reported junction voltage must equal the solved anode voltage and
    // the reported current must satisfy KCL with the series resistor.
    let anode_idx = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("a"))
        .expect("anode node");
    let v_a = result.node_voltages[anode_idx];
    assert!((get("vd") - v_a).abs() < 1e-9, "vd vs solved anode voltage");

    let i_r = (5.0 - v_a) / 1000.0;
    assert!(
        (get("id") - i_r).abs() / i_r.abs() < 1e-6,
        "diode current consistent with resistor current: {} vs {}",
        get("id"),
        i_r
    );
    assert!(get("gd") > 0.0, "conductance positive in forward bias");
    assert!(get("cd").is_finite(), "capacitance is reported");
}

#[test]
fn bjt_report_carries_currents_and_beta() {
    let deck = "\
* bjt op report
vcc c 0 dc 10
vbb bdrv 0 dc 2
rb bdrv b 100k
rc c col 1k
q1 col b 0 qmod
.model qmod NPN (IS=1e-15 BF=100)
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let (_, report) = engine
        .run_dc_op_with_report(&netlist)
        .expect("operating point solves");

    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("q1"))
        .expect("q1 present in OP report");
    assert_eq!(entry.device_kind, "BJT");

    let get = |key: &str| {
        entry
            .params
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
            .unwrap()
    };

    // Forward-active: vbe near 0.7V, ic = beta*ib with beta near BF.
    let vbe = get("vbe");
    assert!((0.55..0.85).contains(&vbe), "forward-active vbe: got {vbe}");
    let beta = get("beta");
    assert!(
        (50.0..150.0).contains(&beta),
        "beta near BF=100: got {beta}"
    );
    assert!(get("ic") > 0.0 && get("ib") > 0.0);
}

/// One deck per device family, so the vocabulary check below runs against
/// labels a real solve produced rather than against hand-built entries.
fn family_decks() -> Vec<(&'static str, String)> {
    vec![
        (
            "MOSFET",
            "* classic level-1 MOSFET\n\
             vdd d 0 dc 5\n\
             vg g 0 dc 2\n\
             m1 d g 0 0 nmod w=10u l=1u\n\
             .model nmod NMOS (LEVEL=1 VTO=1 KP=100u)\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "MOS9",
            "* ngspice MOS9\n\
             vdd d 0 dc 3\n\
             vg g 0 dc 2\n\
             m1 d g 0 0 nmod w=10u l=1u\n\
             .model nmod NMOS LEVEL=9 VTO=0.7 KP=110U GAMMA=0.4 PHI=0.65\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "BSIM3",
            "* BSIM3v3\n\
             vdd d 0 dc 1.8\n\
             vg g 0 dc 1.2\n\
             m1 d g 0 0 n018 w=1u l=0.18u\n\
             .model n018 nmos level=49\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "BSIM4",
            "* BSIM4v4.8\n\
             vdd d 0 dc 1.0\n\
             vg g 0 dc 0.8\n\
             m1 d g 0 0 n45 w=1u l=45n\n\
             .model n45 nmos level=54 version=4.8\n\
             .op\n.end\n"
                .to_owned(),
        ),
        ("B3SOIPD", b3soi_deck(0)),
        ("B3SOIDD", b3soi_deck(1)),
        ("B3SOIFD", b3soi_deck(2)),
        (
            "VDMOS",
            "* power VDMOS\n\
             vd d 0 dc 10\n\
             vg g 0 dc 5\n\
             m1 d g 0 0 irfmod W=0.386 L=2.5u\n\
             .MODEL irfmod NMOS LEVEL=18 VTO=3.5 RS=0.005 M=3\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "BJT",
            "* bipolar\n\
             vcc c 0 dc 10\n\
             vbb bdrv 0 dc 2\n\
             rb bdrv b 100k\n\
             rc c col 1k\n\
             q1 col b 0 qmod\n\
             .model qmod NPN (IS=1e-15 BF=100)\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "DIODE",
            "* junction diode\n\
             v1 in 0 dc 5\n\
             r1 in a 1k\n\
             d1 a 0 dmod\n\
             .model dmod D IS=1e-14 N=1.5\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "RESISTOR",
            "* Xyce LEVEL=2 self-consistent thermal resistor\n\
             v1 in 0 dc 1\n\
             r1 in out rmod l=1u a=1u\n\
             rload out 0 1k\n\
             .model rmod R (LEVEL=2 RESISTIVITY=1 HEATCAPACITY=1)\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "CAPACITOR",
            "* solution-dependent capacitance\n\
             vctrl ctrl 0 dc 0.5\n\
             v1 a 0 dc 1\n\
             r1 a b 1k\n\
             rb b 0 1k\n\
             c1 b 0 C={1p*(1+V(ctrl))}\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "JFET",
            "* Shichman-Hodges JFET\n\
             vd d 0 dc 5\n\
             vg g 0 dc -0.5\n\
             j1 d g 0 jmod\n\
             .model jmod NJF (VTO=-2 BETA=1e-4)\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "JFET2",
            "* Parker-Skellern JFET2\n\
             vd d 0 dc 5\n\
             vg g 0 dc -0.25\n\
             j1 d g 0 psmod area=1\n\
             .model psmod NJF (level=2 beta=1e-3 vt0=-2 lambda=0.02 vbi=1 is=1e-14 n=1)\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "MESFET",
            "* Berkeley legacy MESFET\n\
             vd d 0 dc 3\n\
             vg g 0 dc -0.5\n\
             z1 d g 0 zmod\n\
             .model zmod NMF\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "HFET1",
            "* HFET1 heterostructure FET\n\
             vd d 0 dc 1.0\n\
             vg g 0 dc 0.3\n\
             z1 d g 0 hmod L=1u W=10u\n\
             .model hmod nhfet\n\
             .op\n.end\n"
                .to_owned(),
        ),
        (
            "HFET2",
            "* HFET2 (MESA level 6)\n\
             vd d 0 dc 1.0\n\
             vg g 0 dc 0.3\n\
             z1 d g 0 hmod L=1u W=10u\n\
             .model hmod nhfet level=6 rd=60 rs=60 m=2.57 lambda=0.17\n\
             + vs=1.5e5 mu=0.385 vto=0.13 eta=1.28 sigma0=0.04\n\
             + vsigma=0.1 vsigmat=0.3 nmax=6e15 d1=0.03e-6 d2=0.2e-6\n\
             + di=0.04e-6 delta=3.0 deltad=4.5e-9 gamma=3.0 n=5.0\n\
             .op\n.end\n"
                .to_owned(),
        ),
    ]
}

fn b3soi_deck(soimod: u32) -> String {
    format!(
        "* BSIM3SOI soimod={soimod}\n\
         m1 3 2 0 0 nsoi w=4u l=1u\n\
         rsource 1 2 100k\n\
         rload 3 vdd 25k\n\
         vdd1 vdd 0 5\n\
         vin 1 0 1.44\n\
         .model nsoi nmos level=10 soimod={soimod} capmod=2\n\
         .op\n.end\n"
    )
}

/// Every label an operating-point report emits has to be one a frontend can
/// read back after persisting it, and the label vocabulary is the only
/// authority on which those are. The families are driven through real decks so
/// that a family reporting a fresh quantity fails here rather than in a project
/// the user can no longer save.
///
/// Three emitters stay out of this circuit's reach: the Xyce nonlinear magnetic
/// core, which needs a K card naming a core output; the Xyce-dialect JFET2,
/// which needs a dialect the default configuration does not select; and the
/// generated Verilog-A catalog, which is absent unless a model feature is
/// enabled and whose labels resolve out of that catalog rather than out of the
/// fixed vocabulary.
#[test]
fn every_reported_device_family_uses_readable_labels() {
    let mut families_seen = Vec::new();
    for (family, deck) in family_decks() {
        let netlist =
            Netlist::parse(&deck).unwrap_or_else(|error| panic!("{family} deck parses: {error}"));
        let (_, report) = Engine::new(SimulationConfig::default())
            .run_dc_op_with_report(&netlist)
            .unwrap_or_else(|error| panic!("{family} operating point solves: {error}"));

        for entry in &report.entries {
            let resolve = |label: &'static str, role: &str| {
                assert_eq!(
                    rspice_core::circuit::resolve_op_label(label),
                    Some(label),
                    "{family}: {} reports {role} '{label}', which no reader can restore",
                    entry.name
                );
            };
            resolve(entry.device_kind, "family");
            if let Some(region) = entry.region {
                resolve(region, "region");
            }
            for (name, _) in &entry.params {
                resolve(name, "quantity");
            }
            families_seen.push(entry.device_kind);
        }

        assert!(
            report
                .entries
                .iter()
                .any(|entry| entry.device_kind == family),
            "the {family} deck did not route to that family; it reported {:?}",
            report
                .entries
                .iter()
                .map(|entry| entry.device_kind)
                .collect::<Vec<_>>()
        );
    }

    families_seen.sort_unstable();
    families_seen.dedup();
    let expected = family_decks().len();
    assert!(
        families_seen.len() >= expected,
        "the family sweep lost coverage; it exercised only {families_seen:?}"
    );
}

#[test]
fn bjt_beta_report_retains_gain_at_tiny_multiplicity() {
    let mut config = SimulationConfig::default();
    config.convergence_config.gmin_target = 0.0;
    config.convergence_config.junction_gmin_target = 0.0;
    let engine = Engine::new(config);
    for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
        for multiplicity in [1.0, 1e-40, 1e-200] {
            for bias in [0.0, 0.6] {
                // VBC=0 removes reverse injection. With no Early effect or
                // roll-off, the ideal GP current gain is BF at every M.
                let netlist = Netlist::parse(&format!(
                    "scaled BJT report\nVC c 0 {voltage}\nVB b 0 {voltage}\nQ1 c b 0 qm M={multiplicity}\n.model qm {kind}(LEVEL=1 IS=1e-15 BF=100)\n.options GMIN=0\n.end\n",
                    voltage = polarity * bias,
                )).unwrap();
                let (_, report) = engine.run_dc_op_with_report(&netlist).unwrap();
                let device = report
                    .entries
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case("Q1"))
                    .unwrap();
                let value = |name: &str| {
                    device
                        .params
                        .iter()
                        .find(|(key, _)| *key == name)
                        .unwrap()
                        .1
                };
                if bias == 0.0 {
                    assert_eq!(value("ib"), 0.0);
                    assert_eq!(value("beta"), 0.0);
                } else {
                    assert!(value("ib") != 0.0);
                    assert!(
                        (value("beta") / 100.0 - 1.0).abs() < 1e-12,
                        "{kind} M={multiplicity:e}: beta={}",
                        value("beta")
                    );
                }
            }
        }
    }
}

#[test]
fn transistor_temperature_observations_follow_instance_and_electrothermal_state() {
    let engine = Engine::new(SimulationConfig::default());
    // The selected temperatures deliberately differ from ambient and include
    // a sub-zero value: a magnitude or ambient fallback would be incorrect.
    let netlist = Netlist::parse(
        r#"Temperature observations
Vd d 0 1
Vg g 0 1.5
Vb b 0 0.5
Vj j 0 -0.5
M1 d g 0 0 mm TEMP=-40
M2 d g 0 0 m3 DTEMP=35
Q1 d b 0 qm TEMP=85
J1 d j 0 jm DTEMP=20
.model mm NMOS LEVEL=1 VTO=.7 KP=100u
.model m3 NMOS LEVEL=3 VTO=.7 KP=100u
.model qm NPN IS=1e-16 BF=100
.model jm NJF VTO=-2 BETA=1m
.temp 27
.save @M1[temp] @M2[temp] @Q1[temp] @J1[temp]
.end
"#,
    )
    .unwrap();
    let (_, report) = engine.run_dc_op_with_report(&netlist).unwrap();
    let transient = engine.run_tran(&netlist, 1e-9, 1e-10).unwrap();
    for (name, expected) in [("M1", -40.0), ("M2", 62.0), ("Q1", 85.0), ("J1", 47.0)] {
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
            .unwrap();
        let actual = entry
            .params
            .iter()
            .find(|(label, _)| *label == "temp")
            .unwrap()
            .1;
        assert!(
            (actual - expected).abs() < 1e-10,
            "{name}: {actual} vs {expected}"
        );
        let values = transient
            .try_device_op_waveform_named(name, "temp")
            .unwrap();
        assert_eq!(values.len(), transient.time.len());
        assert!(values.iter().all(|value| (value - expected).abs() < 1e-10));
    }
}

#[test]
fn native_transistor_temperature_reports_cover_all_families_and_soi_self_heating() {
    let engine = Engine::new(SimulationConfig {
        temperature: 350.15,
        ..Default::default()
    });
    for (family, deck) in family_decks()
        .into_iter()
        .filter(|(family, _)| !matches!(*family, "DIODE" | "RESISTOR" | "CAPACITOR"))
    {
        let (_, report) = engine
            .run_dc_op_with_report(&Netlist::parse(&deck).unwrap())
            .unwrap();
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.device_kind == family)
            .unwrap();
        let temperature = entry
            .params
            .iter()
            .find(|(label, _)| *label == "temp")
            .unwrap()
            .1;
        assert!(
            (temperature - 77.0).abs() < 1e-10,
            "{family}: {temperature}"
        );
    }
    for level in [55, 56, 57] {
        let deck = format!(
            "SOI self-heating report\nM1 d g 0 0 nm W=10u L=.35u\nVd d 0 1.5\nVg g 0 1.5\n.model nm NMOS LEVEL={level} SHMOD=1 RTH0=.01 CTH0=1e-6 CAPMOD=2\n.options rspice_dialect=ngspice\n.end\n"
        );
        let (op, report) = engine
            .run_dc_op_with_report(&Netlist::parse(&deck).unwrap())
            .unwrap();
        let rise = op.try_voltage_named("m1.__temp.internal").unwrap();
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("M1"))
            .unwrap();
        let temperature = entry
            .params
            .iter()
            .find(|(label, _)| *label == "temp")
            .unwrap()
            .1;
        assert!(rise > 0.0, "LEVEL={level}: {rise}");
        assert!(
            (temperature - (77.0 + rise)).abs() < 1e-5,
            "LEVEL={level}: temperature={temperature}, rise={rise}"
        );
    }
}

#[test]
fn gp_conductive_power_uses_emitter_relative_voltages_and_the_substrate_current() {
    for (kind, p) in [("NPN", 1.), ("PNP", -1.)] {
        for (sub, vce, vbe, leads) in [
            ("e", 1e-6, 1e-6, ""),
            ("0", 1e-6, 1e-6, ""),
            ("0", 0.8, 0.63, "RC=8 RB=20 RE=10"),
        ] {
            let net = Netlist::parse(&format!(
                "GP power\nVC c e {}\nVB b e {}\nVE e 0 {}\nQ1 c b e {sub} qm\n\
                 .model qm {kind}(BF=100 BR=10 IS=1e-14 SUBS=1 ISS=1e-14 {leads})\n.end\n",
                p * vce,
                p * vbe,
                p * 50.,
            ))
            .unwrap();
            let (op, report) = Engine::default().run_dc_op_with_report(&net).unwrap();
            let current = |name| -p * op.branch_current_named(name).unwrap();
            let mut expected = vce * current("VC") + vbe * current("VB");
            if sub == "0" {
                expected += 50. * current("VE");
            }
            let q = report.entries.iter().find(|e| e.name == "Q1").unwrap();
            let power = q.params.iter().find(|(k, _)| *k == "power").unwrap().1;
            assert!(expected > 0.);
            assert!(
                (power / expected - 1.).abs() < 1e-7,
                "{kind} {sub} {leads}: {power} vs {expected}"
            );
        }
    }
}

#[test]
fn floating_jfet_conductive_power_balances_its_drives_and_includes_leads_once() {
    let engine = Engine::default();
    for (kind, sign) in [("NJF", 1.), ("PJF", -1.)] {
        for (drop, leads) in [(1e-6, ""), (-1e-6, ""), (0.1, "RD=17 RS=53")] {
            let vds = sign * drop;
            let vgs = -sign * 0.25;
            let deck = Netlist::parse(&format!(
                "Floating JFET\nV1 d s {vds}\nVG g s {vgs}\nVS s 0 50\nJ1 d g s jm\n\
                 .model jm {kind}(BETA=1m VTO=-2 LAMBDA=.03 IS=1e-14 {leads})\n.end\n"
            ))
            .unwrap();
            let (op, report) = engine.run_dc_op_with_report(&deck).unwrap();
            let expected = -vds * op.branch_current_named("V1").unwrap()
                - vgs * op.branch_current_named("VG").unwrap();
            let jfet = report
                .entries
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case("j1"))
                .unwrap();
            let power = jfet.params.iter().find(|(k, _)| *k == "power").unwrap().1;
            assert!(expected > 0.);
            assert!(
                (power / expected - 1.).abs() < 1e-7,
                "{kind} {drop} V: {power} vs {expected}"
            );
        }
    }
}

#[test]
fn conductive_power_observations_balance_native_devices_and_owned_series_losses() {
    use rspice_core::netlist::ElementKind;
    let engine = Engine::new(SimulationConfig::default());
    for (family, deck) in family_decks()
        .into_iter()
        .filter(|(family, _)| !matches!(*family, "RESISTOR" | "CAPACITOR"))
    {
        let deck = deck
            .replace(
                "LEVEL=1 VTO=1 KP=100u",
                "LEVEL=1 VTO=1 KP=100u RD=100 RS=50",
            )
            .replace("level=49", "level=49 RSH=100")
            .replace(
                "level=54 version=4.8",
                "level=54 version=4.8 RSH=100 RGATEMOD=1 RSHG=10",
            )
            .replace("capmod=2", "capmod=2 RSH=100")
            .replace("IS=1e-15 BF=100", "IS=1e-15 BF=100 RC=20 RB=50 RE=10")
            .replace("VTO=-2 BETA=1e-4", "VTO=-2 BETA=1e-4 RD=20 RS=10")
            .replace("D IS=1e-14 N=1.5", "D IS=1e-14 N=1.5 RS=20");
        let netlist = Netlist::parse(&deck).unwrap();
        let (op, report) = engine.run_dc_op_with_report(&netlist).unwrap();
        let mut expected = 0.0;
        for element in &netlist.elements {
            let voltage = || {
                op.try_voltage_named(&element.nodes[0]).unwrap()
                    - op.try_voltage_named(&element.nodes[1]).unwrap()
            };
            match element.kind {
                ElementKind::VoltageSource(_) => {
                    expected -= voltage() * op.branch_current_named(&element.name).unwrap()
                }
                ElementKind::Resistor { value, .. } => expected -= voltage().powi(2) / value,
                _ => (),
            }
        }
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.device_kind == family)
            .unwrap();
        let power = entry
            .params
            .iter()
            .find(|(label, _)| *label == "power")
            .unwrap()
            .1;
        assert!(expected > 0.0);
        assert!(
            (power - expected).abs() < 1e-10 + expected.abs() * 1e-5,
            "{family}: {power} vs {expected}"
        );
    }
    // Thermal-node equations are measured in W/K rather than A/V and must
    // never be included in the electrical power sum.
    for level in [55, 56, 57] {
        let deck = format!(
            "SOI conductive power\nM1 d g 0 0 nm W=10u L=.35u\nVd d 0 1.5\nVg g 0 1.5\n.model nm NMOS LEVEL={level} SHMOD=1 RTH0=.01 CTH0=1e-6 CAPMOD=2 RSH=100\n.options rspice_dialect=ngspice\n.end\n"
        );
        let (op, report) = engine
            .run_dc_op_with_report(&Netlist::parse(&deck).unwrap())
            .unwrap();
        let expected = -1.5
            * (op.branch_current_named("Vd").unwrap() + op.branch_current_named("Vg").unwrap());
        let actual = report
            .entries
            .iter()
            .find(|entry| entry.name == "M1")
            .unwrap()
            .params
            .iter()
            .find(|(label, _)| *label == "power")
            .unwrap()
            .1;
        assert!(
            (actual - expected).abs() < 1e-10 + expected.abs() * 1e-5,
            "SOI {level}: {actual} vs {expected}"
        );
    }
    for level in [55, 56, 57] {
        let deck = |ic: &str, sources: &str| {
            format!(
                "SOI IC power\nM1 d g 0 0 nm W=10u L=.35u {ic}\nRd d 0 1meg\nRg g 0 1meg\n{sources}\n.model nm NMOS LEVEL={level} CAPMOD=2\n.options rspice_dialect=ngspice\n.end\n"
            )
        };
        let (_, constrained) = engine
            .run_dc_op_with_report(&Netlist::parse(&deck("IC=.5,1", "")).unwrap())
            .unwrap();
        let (_, reference) = engine
            .run_dc_op_with_report(&Netlist::parse(&deck("", "Vd d 0 .5\nVg g 0 1")).unwrap())
            .unwrap();
        let power = |report: &rspice_core::circuit::DeviceOpReport| {
            report
                .entries
                .iter()
                .find(|entry| entry.name == "M1")
                .unwrap()
                .params
                .iter()
                .find(|(label, _)| *label == "power")
                .unwrap()
                .1
        };
        let actual = power(&constrained);
        let expected = power(&reference);
        assert!(expected > 0.0);
        assert!(
            (actual - expected).abs() < 1e-10 + expected * 1e-5,
            "IC {level}: {actual} vs {expected}"
        );
    }
    let netlist = Netlist::parse("VBIC conductive power\nVc c 0 1.2\nVb b 0 .65\nVth th 0 30\nQ1 c b 0 0 th vm\n.model vm NPN LEVEL=4 IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCI=5 RBI=10 RTH=1000\n.end\n").unwrap();
    let (op, report) = engine.run_dc_op_with_report(&netlist).unwrap();
    let expected = -1.2 * op.branch_current_named("Vc").unwrap()
        - 0.65 * op.branch_current_named("Vb").unwrap();
    let actual = report
        .entries
        .iter()
        .find(|entry| entry.name == "Q1")
        .unwrap()
        .params
        .iter()
        .find(|(label, _)| *label == "power")
        .unwrap()
        .1;
    assert!(
        (actual - expected).abs() < 1e-10 + expected.abs() * 1e-5,
        "VBIC: {actual} vs {expected}"
    );
}

#[test]
fn conductive_power_excludes_capacitor_energy_but_keeps_switching_series_loss() {
    let engine = Engine::new(SimulationConfig::default());
    for (kind, sign) in [("NMOS", 1.0), ("PMOS", -1.0)] {
        let netlist = Netlist::parse(&format!("Capacitive switching loss\nVd d 0 0\nVg g 0 PWL(0 0 2n 0 6n {sign} 10n 0)\nM1 d g 0 0 mm W=1 L=1\n.model mm {kind} LEVEL=1 VTO={} KP=0 IS=1e-30 RD=10 CGDO=1n\n.options GMIN=0\n.save V(g) @M1[power] I(Vd) I(Vg)\n.end\n",sign*100.0)).unwrap();
        let result = engine.run_tran(&netlist, 12e-9, 0.2e-9).unwrap();
        let power = result.try_device_op_waveform_named("M1", "power").unwrap();
        let drain = result.try_branch_current_waveform_named("Vd").unwrap();
        let gate = result.try_branch_current_waveform_named("Vg").unwrap();
        let voltage = result.try_voltage_waveform_named("g").unwrap();
        assert_eq!(power.len(), result.time.len());
        let mut switched = false;
        let mut released = false;
        for i in 0..power.len() {
            let expected = 10.0 * drain[i].powi(2);
            assert!(
                (power[i] - expected).abs() < 1e-10 + 1e-6 * expected,
                "{kind} t={}: {} vs {expected}",
                result.time[i],
                power[i]
            );
            switched |= expected > 1e-4;
            released |= -gate[i] * voltage[i] < -1e-4 && power[i] > 1e-5;
        }
        assert!(
            switched && released,
            "{kind}: must exercise charging and energy return"
        );
    }
}

#[test]
fn diode_temperature_observations_follow_native_dialect_and_instance_overrides() {
    use rspice_core::engine::SpiceDialect;
    let netlist = Netlist::parse("Diode temperature\nV1 a 0 -1\nD1 a 0 DM TEMP=85\nD2 a 0 DM DTEMP=10\nD3 a 0 DM\n.model DM D IS=1e-14\n.end\n").unwrap();
    for spice_dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let engine = Engine::new(SimulationConfig {
            spice_dialect,
            temperature: 313.15,
            ..Default::default()
        });
        let (_, report) = engine.run_dc_op_with_report(&netlist).unwrap();
        for (name, expected) in [("D1", 85.0), ("D2", 50.0), ("D3", 40.0)] {
            let entry = report.entries.iter().find(|e| e.name == name).unwrap();
            let actual = entry
                .params
                .iter()
                .find(|(name, _)| *name == "temp")
                .unwrap()
                .1;
            assert!(
                (actual - expected).abs() < 1e-10,
                "{spice_dialect:?}: {name} = {actual}"
            );
        }
    }
}

#[test]
fn intrinsic_voltage_observations_preserve_polarity_and_series_drops() {
    let deck = "Intrinsic voltage observations\n\
        Vd d 0 -2\nVg g 0 -1.2\nM1 d g 0 0 PM W=10u L=1u NRD=1 NRS=1\n\
        .model PM PMOS LEVEL=54 VTH0=-0.4 TOXE=3n U0=0.02 RSH=100\n\
        Vc c 0 2\nVb b 0 0.7\nQ1 c b 0 QM\n\
        .model QM NPN IS=1e-14 BF=100 RC=100 RB=100 RE=10\n\
        Va a 0 0.8\nD1 a 0 DM\n.model DM D IS=1e-12 RS=100\n.end\n";
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let circuit = engine.build_circuit(&netlist).unwrap();
    let (_, report) = engine.run_dc_op_with_report(&netlist).unwrap();
    let get = |device: &str, label: &str| {
        report
            .entries
            .iter()
            .find(|entry| entry.name == device)
            .unwrap()
            .params
            .iter()
            .find(|(name, _)| *name == label)
            .unwrap()
            .1
    };
    let vgs = get("M1", "vgs_intrinsic");
    assert!(
        vgs < -0.1 && vgs > -1.2,
        "PMOS physical Vgs behind source resistance: {vgs}"
    );
    assert!((vgs - get("M1", "vds_intrinsic") - get("M1", "vgd_intrinsic")).abs() < 1e-14);
    assert!((vgs - get("M1", "vbs_intrinsic") - get("M1", "vgb_intrinsic")).abs() < 1e-14);
    let vbe = get("Q1", "vbe_intrinsic");
    let expected_vbe = 0.7 - 100.0 * get("Q1", "ib") + 10.0 * get("Q1", "ie");
    assert!((vbe - expected_vbe).abs() < 1e-8, "{vbe} vs {expected_vbe}");
    assert!(vbe < 0.69 && vbe > 0.1);
    assert!((get("Q1", "vce_intrinsic") - vbe + get("Q1", "vbc_intrinsic")).abs() < 1e-14);
    let vak = get("D1", "vak_intrinsic");
    assert!((vak + 100.0 * get("D1", "id") - 0.8).abs() < 1e-8);
    for (device, labels) in circuit.intrinsic_voltage_catalog() {
        for label in labels {
            assert!(get(&device, label.as_str()).is_finite());
            assert!(rspice_core::circuit::resolve_op_label(label.as_str()).is_some());
        }
    }
}

/// 5 V drives a diode through 500 \u{3a9} and a divider of two 1 k\u{3a9} beside it.
/// The diode's junction stands at 0.71 V behind its own 10 \u{3a9}, so 8.41 mA
/// flow into it and 2.5 mA into the divider: 54.6 mW in all, all of it out of
/// the source, and 35.4 mW of it in the 500 \u{3a9}.
#[test]
fn the_power_of_an_operating_point_counts_every_part() {
    let deck = "\
* power
V1 in 0 5
R1 in a 500
D1 a 0 DX
R2 in b 1k
R3 b 0 1k
.model DX D(IS=1e-14 RS=10)
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let (op, _) = engine
        .run_dc_op_with_report(&netlist)
        .expect("operating point solves");
    let power = op.power.as_ref().expect("an operating point has its power");
    let into_diode = (5.0 - op.try_voltage_named("a").unwrap()) / 500.0;
    let expected = 5.0 * (into_diode + 2.5e-3);
    assert!((expected - 54.6e-3).abs() < 0.1e-3, "{expected}");
    assert!(
        (power.dissipated - expected).abs() < 1e-6 * expected,
        "{power:?}"
    );
    assert!(
        (power.delivered - expected).abs() < 1e-6 * expected,
        "{power:?}"
    );
    let (largest, most) = power.largest.as_ref().expect("a part takes most");
    assert!(largest.eq_ignore_ascii_case("R1"), "{largest}");
    let in_r1 = 500.0 * into_diode * into_diode;
    assert!((most - in_r1).abs() < 1e-6 * in_r1, "{most} vs {in_r1}");
    assert_eq!(power.uncounted, 0);
}

/// 1 kV across 1 k\u{3a9} is 1 kW. The controlled source feeds ground from ground,
/// so the circuit solves whatever it carries, but 1 kV times its gain is more
/// than a number can hold: its power is not known, and the rest is.
#[test]
fn a_part_whose_current_cannot_be_read_leaves_the_operating_point_solved() {
    let deck = "\
* power of a part that cannot be read
V1 in 0 1k
R1 in 0 1k
G1 0 0 in 0 1e306
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let (op, _) = engine
        .run_dc_op_with_report(&netlist)
        .expect("operating point solves");
    assert_eq!(op.try_voltage_named("in"), Some(1e3));
    let power = op.power.expect("an operating point has its power");
    assert_eq!(power.uncounted, 1, "{power:?}");
    assert!((power.dissipated - 1e3).abs() < 1e-6, "{power:?}");
    assert!((power.delivered - 1e3).abs() < 1e-6, "{power:?}");
}
