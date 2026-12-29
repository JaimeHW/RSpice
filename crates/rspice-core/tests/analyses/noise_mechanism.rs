//! Every mechanism a noise run names must be one a result can be written with.
//!
//! A frontend persists the ranked contributor table verbatim: each row carries
//! its device and its mechanism as text. So the mechanisms this engine emits
//! are part of the saved-result format, and one that falls outside the shape
//! [`is_persistable_noise_mechanism`] describes produces a run that cannot be
//! saved at all.
//!
//! The decks below cover every family that names a mechanism of its own, plus
//! the families that fall back to their broad source type, and each is solved
//! for real rather than fixtured, so the check is against what the engine
//! actually emitted.

use rspice_core::NoAbort;
use rspice_core::analysis::{IntegratedNoise, is_persistable_noise_mechanism};
use rspice_core::config::MosNoiseModel;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

/// Common band: two decades, enough points for the band integration that the
/// ranked summary is built from.
const FREQUENCIES: [f64; 5] = [1.0e1, 1.0e2, 1.0e3, 1.0e4, 1.0e5];

/// Solve a deck's noise analysis and hand back the ranked summary the
/// frontends persist.
fn ranked_mechanisms(family: &str, deck: &str, output: &str, input: &str) -> Vec<(String, String)> {
    let netlist =
        Netlist::parse(deck).unwrap_or_else(|error| panic!("{family} deck parses: {error}"));
    let results = Engine::new(SimulationConfig::default())
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            output,
            None,
            input,
            &FREQUENCIES,
            300.15,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("{family} noise analysis runs: {error}"));
    IntegratedNoise::new(results)
        .contribution_summary()
        .into_iter()
        .map(|contribution| (contribution.device_name, contribution.mechanism))
        .collect()
}

fn noise_decks() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![
        (
            "MOSFET",
            "* classic level-1 MOSFET noise\n\
             vdd dd 0 dc 5\n\
             rl dd d 10k\n\
             vin g 0 dc 2 ac 1\n\
             m1 d g 0 0 nmod w=10u l=1u\n\
             .model nmod NMOS (LEVEL=1 VTO=1 KP=100u RD=10 RS=10 KF=1e-24 AF=1)\n\
             .end\n",
            "d",
            "vin",
        ),
        (
            "BSIM3",
            "* BSIM3v3 noise\n\
             vdd dd 0 dc 1.8\n\
             rl dd d 10k\n\
             vin g 0 dc 1.2 ac 1\n\
             m1 d g 0 0 n018 w=1u l=0.18u\n\
             .model n018 nmos level=49 noimod=1 kf=1e-24 af=1 rsh=5 hdif=1u\n\
             .end\n",
            "d",
            "vin",
        ),
        (
            "BSIM4",
            "* BSIM4v4.8 noise\n\
             vdd dd 0 dc 1.0\n\
             rl dd d 10k\n\
             vin g 0 dc 0.8 ac 1\n\
             m1 d g 0 0 n45 w=1u l=45n\n\
             .model n45 nmos level=54 version=4.8 fnoimod=1 tnoimod=0\n\
             .end\n",
            "d",
            "vin",
        ),
        (
            "BSIM4 tnoiMod=2",
            "* BSIM4 correlated channel/gate thermal noise\n\
             vdd dd 0 dc 1.0\n\
             rl dd d 10k\n\
             vin g 0 dc 0.8 ac 1\n\
             m1 d g 0 0 n45 w=1u l=45n\n\
             .model n45 nmos level=54 version=4.8 fnoimod=1 tnoimod=2\n\
             .end\n",
            "d",
            "vin",
        ),
        (
            "BJT",
            "* Gummel-Poon bipolar noise\n\
             vcc cc 0 dc 10\n\
             rl cc c 10k\n\
             vin bb 0 dc 0.75 ac 1\n\
             rb bb b 1k\n\
             q1 c b 0 qmod\n\
             .model qmod NPN (IS=1e-16 BF=100 RB=100 RC=10 RE=1 KF=1e-14 AF=1)\n\
             .end\n",
            "c",
            "vin",
        ),
        (
            "VBIC",
            "* VBIC bipolar noise\n\
             vcc cc 0 dc 3\n\
             rl cc c 10k\n\
             vin bb 0 dc 0.8 ac 1\n\
             rbb bb b 1k\n\
             q1 c b 0 vmod\n\
             .model vmod NPN (LEVEL=4 IS=1e-16 NF=1 RCX=10 RBX=50 RE=1 KFN=1e-14 AFN=1 BFN=1)\n\
             .end\n",
            "c",
            "vin",
        ),
        (
            "DIODE",
            "* junction diode noise\n\
             vin in 0 dc 1 ac 1\n\
             r1 in a 1k\n\
             d1 a 0 dmod\n\
             .model dmod D IS=1e-14 N=1.5 KF=1e-16 AF=1\n\
             .end\n",
            "a",
            "vin",
        ),
        (
            "JFET",
            "* junction FET noise\n\
             vdd dd 0 dc 5\n\
             rl dd d 10k\n\
             vin g 0 dc -0.5 ac 1\n\
             j1 d g 0 jmod\n\
             .model jmod NJF (VTO=-2 BETA=1m KF=1e-18 AF=1 RD=10 RS=5)\n\
             .end\n",
            "d",
            "vin",
        ),
        (
            "RESISTOR",
            "* resistor thermal and model-card flicker noise\n\
             vin in 0 dc 1 ac 1\n\
             r1 in out rmod 1k\n\
             r2 out 0 2k\n\
             .model rmod R (KF=1e-18 AF=1)\n\
             .end\n",
            "out",
            "vin",
        ),
    ]
}

/// The property that failed: a reader agrees with the emitter about what a
/// mechanism may contain, so nothing the engine names refuses the write.
#[test]
fn every_ranked_mechanism_is_one_a_result_can_be_written_with() {
    for (family, deck, output, input) in noise_decks() {
        let ranked = ranked_mechanisms(family, deck, output, input);
        assert!(
            !ranked.is_empty(),
            "{family} deck contributes no ranked noise; the check would be vacuous"
        );
        for (device, mechanism) in ranked {
            assert!(
                is_persistable_noise_mechanism(&mechanism),
                "{family}: {device} contributes '{mechanism}', which no result can be written with"
            );
        }
    }
}

/// The property a probe rests on: `DNO(M1)` resolves its argument against the
/// deck's element names, so a ranked row that names anything else is a
/// contribution no probe can reach -- and, because the whole-device query sums
/// the rows that carry the device, a contribution the whole-device answer
/// silently leaves out. Mechanisms belong in the mechanism column; the device
/// column is the instance the netlist spells.
#[test]
fn every_ranked_device_is_one_the_deck_names() {
    for (family, deck, output, input) in noise_decks() {
        let netlist =
            Netlist::parse(deck).unwrap_or_else(|error| panic!("{family} deck parses: {error}"));
        let instances = netlist
            .elements
            .iter()
            .map(|element| element.name.as_str())
            .collect::<Vec<_>>();
        for (device, mechanism) in ranked_mechanisms(family, deck, output, input) {
            assert!(
                instances
                    .iter()
                    .any(|instance| instance.eq_ignore_ascii_case(&device)),
                "{family}: '{device}' contributes '{mechanism}' but is not an element of the                  deck, so no DNO({device}) can reach it; the deck names {instances:?}"
            );
        }
    }
}

/// The families whose per-mechanism identities were refused outright. Their
/// mechanisms come from the device model rather than from the broad source
/// type, so they are the ones a reader restricted to the source-type labels
/// could never take back.
#[test]
fn the_mosfet_and_bipolar_mechanisms_are_the_model_s_own() {
    let decks = noise_decks();
    let expected: [(&str, &[&str]); 6] = [
        ("MOSFET", &["ID", "FN", "RD", "RS"]),
        ("BSIM4", &["ID", "FN"]),
        ("BSIM4 tnoiMod=2", &["ID", "FN", "CORL"]),
        ("BJT", &["IC", "IB", "FN", "RB", "RC", "RE"]),
        (
            "VBIC",
            &[
                "IC", "IBE", "IBEX", "IBEP", "RCX", "RBX", "RE", "RBP", "FN", "FN_BEP",
            ],
        ),
        ("JFET", &["ID", "IGS", "IGD", "FN", "RD", "RS"]),
    ];

    for (family, mechanisms) in expected {
        let (_, deck, output, input) = decks
            .iter()
            .find(|(name, ..)| *name == family)
            .copied()
            .unwrap_or_else(|| panic!("{family} deck present"));
        let ranked = ranked_mechanisms(family, deck, output, input);
        let emitted = ranked
            .iter()
            .map(|(_, mechanism)| mechanism.as_str())
            .collect::<Vec<_>>();
        for mechanism in mechanisms {
            assert!(
                emitted.contains(mechanism),
                "{family} reports {mechanism}; got {emitted:?}"
            );
        }
    }
}

#[test]
fn the_physical_shunt_keeps_its_noise_when_a_resistor_claims_its_name() {
    use rspice_core::analysis::{NoiseContributionProbe, NoiseContributionProbeError};
    let engine = Engine::default();
    let current = 4.0 * 1.380_649e-23 * 300.15 / 1000.0;
    // The two 1k resistors and a noiseless 2k load present 400 ohms.
    let voltage = current * 400.0 * 400.0;
    for (spec, noisy) in [
        ("1k noiseless", false),
        ("1k rm\n.model rm R noiseless", false),
        ("1k", true),
        ("1k\n.options device zeroresistancetol=1k", true),
        ("R={1k+v(out)}", true),
    ] {
        let deck = |drive| {
            Netlist::parse(&format!(
                "shunt owners\n{drive}\nrShUnT out 0 {spec}\nRshunt_1 out 0 2k noiseless\n\
             .options rshunt=1k\n.end"
            ))
            .unwrap()
        };
        let input = deck("I1 0 out AC 1");
        let result = engine
            .run_noise_named_with_input_source_and_abort(
                &input,
                "out",
                None,
                "I1",
                &[1e3],
                300.15,
                &NoAbort,
            )
            .unwrap();
        let point = &result[0];
        let probe = |name| point.contribution(&NoiseContributionProbe::parse(name).unwrap());
        let check = |got: f64, want: f64| {
            assert!(
                (got / want - 1.0).abs() < 1e-10,
                "{spec}: {got:e} vs {want:e}"
            );
        };
        let copies = if noisy { 2.0 } else { 1.0 };
        check(point.output_noise_density, copies * voltage);
        check(probe("DNO(Rshunt_2)").unwrap(), voltage);
        check(probe("DNI(RSHUNT_2)").unwrap(), current);
        if noisy {
            check(probe("DNO(rshunt)").unwrap(), voltage);
        } else {
            assert!(matches!(
                probe("DNO(rshunt)"),
                Err(NoiseContributionProbeError::UnknownDevice(_))
            ));
        }
        if spec == "1k noiseless" {
            let periodic = engine
                .run_pnoise(&input, 1e6, &[1e3], "out", None, None, 0)
                .unwrap();
            assert!(
                periodic.contributors[0]
                    .0
                    .eq_ignore_ascii_case("RSHUNT_2:out thermal")
            );
            check(periodic.output_noise[0], voltage);
        }
        let cy = engine
            .run_port_noise_correlation_with_abort(
                &deck("V1 out 0 0"),
                &["V1".into()],
                &[1e3],
                300.15,
                &NoAbort,
            )
            .unwrap();
        check(cy[0].current_correlation[0][0].re, copies * current);
    }
}

#[test]
fn fet_series_noise_is_addressable_by_the_authored_device_and_lead() {
    use rspice_core::analysis::NoiseContributionProbe;
    let run = |body: &str| {
        let netlist = Netlist::parse(&format!("lead noise\nI1 0 out AC 1\n{body}\n.end")).unwrap();
        Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "out",
                None,
                "I1",
                &[1e3],
                300.15,
                &NoAbort,
            )
            .unwrap()
            .remove(0)
    };
    for (device, body) in [
        (
            "X1.J1",
            "X1 out cell\n.subckt cell d\nJ1 d 0 0 jm\n.model jm NJF Cgd=1n RD=10 RS=5\n.ends",
        ),
        (
            "Z1",
            "Z1 out 0 0 zm\n.model zm NMF LEVEL=3 RD=10 RS=5 RG=2 RI=1 RF=4",
        ),
    ] {
        let point = run(body);
        let read = |name: &str| {
            point
                .contribution(&NoiseContributionProbe::parse(name).unwrap())
                .unwrap()
        };
        // The ideal current drive sends the full RD noise voltage to out.
        let rd = 4. * rspice_core::constants::K_BOLTZMANN * 300.15 * 10.;
        assert!((read(&format!("DNO({device},RD)")) / rd - 1.).abs() < 1e-12);
        assert!((read(&format!("DNO({device})")) / point.output_noise_density - 1.).abs() < 1e-12);
        assert!(
            (read(&format!("DNI({device})")) / point.input_referred_density - 1.).abs() < 1e-12
        );
    }
    let quiet = run("J1 out 0 0 jm noiseless\n.model jm NJF RD=10 RS=5");
    assert_eq!(quiet.output_noise_density, 0.);
    let user = run("Rj1.__rd out 0 1k");
    assert_eq!(user.contributions[0].identity.device, "RJ1.__RD");
    assert!(user.contributions[0].identity.mechanism.is_none());
}

#[test]
fn classic_mos_signed_noise_reaches_output_and_port_analyses() {
    use rspice_core::analysis::{NoiseContributionProbe, noise::PhysicalConstants};
    use rspice_core::engine::SpiceDialect;
    for (dialect, law) in [
        (SpiceDialect::BestAvailable, MosNoiseModel::Nlev),
        (SpiceDialect::Ngspice, MosNoiseModel::Nlev),
        (SpiceDialect::Xyce, MosNoiseModel::Nlev),
        (SpiceDialect::Xyce, MosNoiseModel::FixedCurrent),
    ] {
        let constants = PhysicalConstants::CODATA_2018;
        let engine = Engine::new(SimulationConfig {
            mos_noise_model: law,
            ..SimulationConfig::default().with_spice_dialect(dialect)
        });
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for nlev in 0..=3 {
                for (af, ef) in [(-0.5, -0.25), (0.0, 0.0), (1.3, 1.2)] {
                    let make = |kf, port| {
                        let load = if port {
                            format!("VD d 0 {}", p * 2.0)
                        } else {
                            format!("VDD supply 0 {}\nRL supply d 1k", p * 3.0)
                        };
                        Netlist::parse(&format!(
                            "Classic MOS noise transport\n{load}\nVIN g 0 DC {} AC 1\nM1 d g 0 0 mm W=2u L=1u M=5\n.model mm {kind}(VTO={p} KP=100u TOX=20n IS=0 KF={kf} AF={af} EF={ef} NLEV={nlev})\n.options GMIN=0 RELTOL=1e-9 ABSTOL=1e-14 VNTOL=1e-11\n.end\n", p*1.4)).unwrap()
                    };
                    let frequencies = [1000.0, 10_000.0];
                    let output = engine
                        .run_noise_named_with_input_source_and_abort(
                            &make(1e-24, false),
                            "d",
                            None,
                            "VIN",
                            &frequencies,
                            300.15,
                            &NoAbort,
                        )
                        .unwrap();
                    let port = engine
                        .run_port_noise_correlation_with_abort(
                            &make(1e-24, true),
                            &["VD".into()],
                            &frequencies,
                            300.15,
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    let quiet = engine
                        .run_port_noise_correlation_with_abort(
                            &make(0.0, true),
                            &["VD".into()],
                            &frequencies,
                            300.15,
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    let cox = 3.9 * 8.854_214_871e-12 / 20e-9;
                    for (i, &f) in frequencies.iter().enumerate() {
                        // Independent square-law saturation: Id=16 uA,
                        // gm=80 uS per instance; five independent instances.
                        let expected = if law == MosNoiseModel::FixedCurrent {
                            5e-24 * (16e-6_f64).powf(af) / (f * 2e-12 * cox * cox)
                        } else {
                            match nlev {
                                0 => 5e-24 * (16e-6_f64).powf(af) / (f.powf(ef) * 1e-12 * cox),
                                1 => 5e-24 * (16e-6_f64).powf(af) / (f.powf(ef) * 2e-12 * cox),
                                _ => 5e-24 * (80e-6_f64).powi(2) / (f.powf(af) * 2e-12 * cox),
                            }
                        };
                        let contribution = |name| {
                            output[i]
                                .contribution(&NoiseContributionProbe::parse(name).unwrap())
                                .unwrap()
                        };
                        let measured = contribution("DNO(M1,FN)") / contribution("DNO(RL)")
                            * (4.0 * constants.boltzmann * 300.15 / 1000.0);
                        let port_measured = port[i].current_correlation[0][0].re
                            - quiet[i].current_correlation[0][0].re;
                        for actual in [measured, port_measured] {
                            assert!(
                                (actual - expected).abs() < expected * 2e-7,
                                "{dialect:?} {law:?} {kind} NLEV={nlev} AF={af} EF={ef} f={f}: {actual:e} vs {expected:e}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn extreme_mos_flicker_power_reaches_output_and_port_analyses() {
    use rspice_core::analysis::NoiseContributionProbe;
    let mut config = SimulationConfig::default();
    config.convergence_config.gmin_target = 0.0;
    config.convergence_config.junction_gmin_target = 0.0;
    let engine = Engine::new(config);
    for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
        // Independent 100-digit evaluation of the square-law Id=16 uA
        // and Cox=3.9*epsilon0/20 nm, with five parallel instances at 1 kHz.
        for (kf, af, expected) in [
            (1e-260, -80.0, 1.355_772_196_661_055_7e136),
            (1e280, 80.0, 6.185_630_138_289_223e-92),
        ] {
            let deck = |port| {
                let load = if port {
                    format!("VD d 0 {}", p * 2.0)
                } else {
                    format!("VDD supply 0 {}\nRL supply d 1k", p * 3.0)
                };
                Netlist::parse(&format!(
                    "Extreme MOS noise\n{load}\nVIN g 0 DC {} AC 1\nM1 d g 0 0 mm W=2u L=1u M=5\n.model mm {kind}(VTO={p} KP=100u TOX=20n IS=0 KF={kf} AF={af} NLEV=0)\n.options GMIN=0 RELTOL=1e-9 ABSTOL=1e-14 VNTOL=1e-11\n.end\n", p*1.4)).unwrap()
            };
            let result = engine
                .run_noise_named_with_input_source_and_abort(
                    &deck(false),
                    "d",
                    None,
                    "VIN",
                    &[1000.0],
                    300.15,
                    &NoAbort,
                )
                .unwrap();
            let density = result[0]
                .contribution(&NoiseContributionProbe::parse("DNO(M1,FN)").unwrap())
                .unwrap();
            // Lambda=0: the 1 kohm load supplies an exact 1e6 V^2/A^2 gain.
            assert!(
                (density / 1e6 - expected).abs() < expected * 5e-11,
                "{kind} AF={af}: output PSD {density:e}, expected source {expected:e}"
            );
            if af < 0.0 {
                let port = engine
                    .run_port_noise_correlation_with_abort(
                        &deck(true),
                        &["VD".into()],
                        &[1000.0],
                        300.15,
                        &rspice_core::NoAbort,
                    )
                    .unwrap();
                // Here flicker is more than 150 decades above thermal noise.
                let density = port[0].current_correlation[0][0].re;
                assert!((density - expected).abs() < expected * 5e-11);
            }
        }
    }
}

#[test]
fn mos1_nlev3_channel_noise_matches_charge_in_triode_and_saturation() {
    use rspice_core::analysis::noise::PhysicalConstants;
    use rspice_core::engine::SpiceDialect;
    for (dialect, law) in [
        (SpiceDialect::BestAvailable, MosNoiseModel::Nlev),
        (SpiceDialect::Ngspice, MosNoiseModel::Nlev),
        (SpiceDialect::Xyce, MosNoiseModel::Nlev),
        (SpiceDialect::Xyce, MosNoiseModel::FixedCurrent),
    ] {
        let mut config = SimulationConfig {
            mos_noise_model: law,
            ..SimulationConfig::default().with_spice_dialect(dialect)
        };
        config.convergence_config.gmin_target = 0.0;
        config.convergence_config.junction_gmin_target = 0.0;
        let engine = Engine::new(config);
        let kb = PhysicalConstants::CODATA_2018.boltzmann;
        for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            for inverse in [false, true] {
                for body in [-0.5_f64, 0.0, 0.2] {
                    for vds in [0.0_f64, 0.1, 0.4, 2.0] {
                        for nlev in [2, 3] {
                            for gdsnoi in [0.0, 1.0, 10.0] {
                                let netlist = Netlist::parse(&format!(
                                    "MOS channel charge noise\nVD d 0 {}\nVS s 0 {}\nVG g 0 {}\nVB b 0 {}\nM1 d g s b mm W=2u L=1u M=2.5 NF=2\n.model mm {kind}(LEVEL=1 VTO={p} KP=100u LD=0.1u GAMMA=0.4 PHI=0.6 LAMBDA=0.1 IS=0 NLEV={nlev} GDSNOI={gdsnoi})\n.options GMIN=0\n.end\n",
                                    if inverse {0.0} else {p*vds},if inverse {p*vds} else {0.0},p*1.4,p*body)).unwrap();
                                let value = engine
                                    .run_port_noise_correlation_with_abort(
                                        &netlist,
                                        &["VD".into()],
                                        &[1000.0],
                                        300.15,
                                        &rspice_core::NoAbort,
                                    )
                                    .unwrap()[0]
                                    .current_correlation[0][0]
                                    .re;
                                let sqrt_phi = 0.6_f64.sqrt();
                                let vth = if body > 0.0 {
                                    1.0 - 0.4 * body / (2.0 * sqrt_phi)
                                } else {
                                    1.0 + 0.4 * ((0.6 - body).sqrt() - sqrt_phi)
                                };
                                let overdrive = 1.4 - vth;
                                let beta = 100e-6 * 2e-6 / 0.8e-6 * 5.0;
                                let conductance = if nlev == 3 && law != MosNoiseModel::FixedCurrent
                                {
                                    let alpha = if vds >= overdrive {
                                        0.0
                                    } else {
                                        1.0 - vds / overdrive
                                    };
                                    (2.0 / 3.0)
                                        * gdsnoi
                                        * beta
                                        * overdrive
                                        * (1.0 + alpha + alpha * alpha)
                                        / (1.0 + alpha)
                                } else {
                                    (2.0 / 3.0) * beta * vds.min(overdrive) * (1.0 + 0.1 * vds)
                                };
                                let expected = 4.0 * kb * 300.15 * conductance;
                                assert!(
                                    (value - expected).abs() <= expected * 2e-10,
                                    "{dialect:?} {law:?} {kind} inverse={inverse} body={body} Vds={vds} NLEV={nlev} GDSNOI={gdsnoi}: {value:e} vs {expected:e}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn invalid_mos_channel_noise_controls_fail_in_stationary_and_periodic_analyses() {
    for control in [
        "NLEV=3 GDSNOI=-1",
        "NLEV=3 TNOIA=-1",
        "NLEV=3 GAMMA_NOISE=-1",
        "NLEV=0.5",
    ] {
        let netlist=Netlist::parse(&format!(
            "Invalid MOS noise control\nVG g 0 1.4\nVD d 0 2\nM1 d g 0 0 mm\n.model mm NMOS(VTO=1 KP=100u IS=0 {control})\n.end\n")).unwrap();
        let engine = Engine::default();
        let errors = [
            engine
                .run_port_noise_correlation_with_abort(
                    &netlist,
                    &["VD".into()],
                    &[1000.0],
                    300.15,
                    &rspice_core::NoAbort,
                )
                .unwrap_err(),
            engine
                .run_pnoise(&netlist, 1e6, &[1e4], "d", None, None, 0)
                .unwrap_err(),
        ];
        for error in errors {
            let message = error.to_string();
            assert!(
                message.contains("M1:ID") && message.contains("MOS"),
                "{control}: {message}"
            );
        }
    }
}

#[test]
fn mos_flicker_coefficients_outside_f64_range_preserve_in_band_noise() {
    use rspice_core::analysis::NoiseContributionProbe;
    use rspice_core::engine::SpiceDialect;
    let cox = 3.9 * 8.854_214_871e-12 / 20e-9;
    for (dialect, law) in [
        (SpiceDialect::Ngspice, MosNoiseModel::Nlev),
        (SpiceDialect::Xyce, MosNoiseModel::Nlev),
        (SpiceDialect::Xyce, MosNoiseModel::FixedCurrent),
    ] {
        let mut config = SimulationConfig {
            mos_noise_model: law,
            ..SimulationConfig::default().with_spice_dialect(dialect)
        };
        config.convergence_config.gmin_target = 0.0;
        config.convergence_config.junction_gmin_target = 0.0;
        let engine = Engine::new(config);
        for nlev in 0..=3 {
            if law == MosNoiseModel::FixedCurrent && nlev != 0 {
                continue;
            }
            for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                for (kf, m, exponent) in [(1e308, 5.0, 10), (f64::from_bits(1), 1e-20, -10)] {
                    let current_law = nlev < 2 || law == MosNoiseModel::FixedCurrent;
                    let af = if !current_law || law == MosNoiseModel::FixedCurrent {
                        exponent
                    } else {
                        0
                    };
                    let make = |port| {
                        let supply = if port {
                            format!("VD d 0 {}", p * 2.0)
                        } else {
                            format!("VDD supply 0 {}\nRL supply d 1k", p * 3.0)
                        };
                        Netlist::parse(&format!(
                            "MOS coefficient range\n{supply}\nVIN g 0 DC {} AC 1\nM1 d g 0 0 mm W=2u L=1u M={m}\n.model mm {kind}(VTO={p} KP=100u TOX=20n IS=0 KF={kf} AF={af} EF={exponent} NLEV={nlev} GAMMA_NOISE=0)\n.options GMIN=0\n.end\n",p*1.4)).unwrap()
                    };
                    let frequencies = [1e4_f64, 2e4];
                    let scalar = engine
                        .run_noise_named_with_input_source_and_abort(
                            &make(false),
                            "d",
                            None,
                            "VIN",
                            &frequencies,
                            300.15,
                            &NoAbort,
                        )
                        .unwrap();
                    let port = engine
                        .run_port_noise_correlation_with_abort(
                            &make(true),
                            &["VD".into()],
                            &frequencies,
                            300.15,
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    for (i, &frequency) in frequencies.iter().enumerate() {
                        // Reorder the independent square-law formula so the
                        // reference never materializes the unrepresentable 1-Hz coefficient.
                        let expected = if law == MosNoiseModel::FixedCurrent {
                            (kf * (16e-6_f64).powi(af)) / frequency * m / (2e-12 * cox * cox)
                        } else {
                            let frequency_scaled = kf / frequency.powi(exponent);
                            if current_law {
                                frequency_scaled / (if nlev == 0 { 1e-12 } else { 2e-12 } * cox) * m
                            } else {
                                frequency_scaled * (80e-6_f64).powi(2) / (2e-12 * cox) * m
                            }
                        };
                        let contribution = scalar[i]
                            .contribution(&NoiseContributionProbe::parse("DNO(M1,FN)").unwrap())
                            .unwrap();
                        for actual in [port[i].current_correlation[0][0].re, contribution / 1e6] {
                            assert!(expected.is_normal());
                            assert!(
                                (actual - expected).abs() < expected * 3e-11,
                                "{dialect:?} {law:?} {kind} NLEV={nlev} KF={kf:e} M={m} f={frequency}: {actual:e} vs {expected:e}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn vbic_flicker_port_spectrum_preserves_multiplicity_range() {
    let mut config = SimulationConfig::default();
    config.convergence_config.gmin_target = 0.0;
    config.convergence_config.junction_gmin_target = 0.0;
    config.convergence_config.voltage_abstol = 1e-13;
    config.convergence_config.voltage_reltol = 1e-12;
    config.convergence_config.current_abstol = 1e-40;
    config.convergence_config.residual_reltol = 1e-12;
    let engine = Engine::new(config);
    let frequencies = [1.0_f64, 1e4];
    for level in [4, 9] {
        for (kind, p) in [("NPN", 1.0), ("PNP", -1.0)] {
            let make = |m, kfn| {
                let substrate = " 0";
                Netlist::parse(&format!(
                    "VBIC flicker port range\nVc c 0 0\nVb b 0 {}\nQ1 c b 0{substrate} vm M={m}\n\
                     .model vm {kind}(LEVEL={level} IS=1e-40 IBEI=1e-18 IBCI=0 IBEIP=1e-18 ISP=0 WBE=1 RCX=0 RCI=0 RBX=0 RBI=0 RE=0 RBP=0 RS=0 GMIN=0 KFN={kfn} AFN=20 BFN=1 TNOM=27)\n.options gmin=0\n.end\n",
                    p * 0.7
                )).unwrap()
            };
            for (m, kfn) in [(1e-20, 1e160), (1e20, 1e160), (1e20, 1e300)] {
                // Retain the complete unit-port transfer: VBIC 1.3 inserts
                // finite internal resistances even when authored as zero.
                let reference = engine
                    .run_port_noise_correlation_with_abort(
                        &make(1.0, kfn),
                        &["Vb".into()],
                        &frequencies,
                        300.15,
                        &rspice_core::NoAbort,
                    )
                    .unwrap();
                let points = engine
                    .run_port_noise_correlation_with_abort(
                        &make(m, kfn),
                        &["Vb".into()],
                        &frequencies,
                        300.15,
                        &rspice_core::NoAbort,
                    )
                    .unwrap();
                for ((point, reference), frequency) in
                    points.iter().zip(&reference).zip(frequencies)
                {
                    // White noise is negligible in these high-flicker fixtures.
                    let expected = reference.current_correlation[0][0].re * m;
                    let actual = point.current_correlation[0][0].re;
                    assert!(expected.is_normal());
                    assert!(
                        (actual - expected).abs() < expected * 2e-10,
                        "LEVEL={level} {kind} M={m:e} KFN={kfn:e} f={frequency}: {actual:e} vs {expected:e}"
                    );
                }
            }
        }
    }
}

fn semiconductor_flicker_deck(family: &str, m: f64, kf: f64, af: f64, zero: bool) -> Netlist {
    let (bias, device, model) = match family {
        "D" => (0.1, format!("D1 p 0 mm M={m}"), "D(IS=1e-14"),
        "Q" => (
            0.1,
            format!("VC c 0 {}\nQ1 c p 0 mm M={m}", if zero { 0 } else { 1 }),
            "NPN(IS=1e-14 BF=100",
        ),
        "JR" => (
            -0.1,
            format!("VG g 0 0\nJ1 p g 0 mm M={m}"),
            "NJF(VTO=-2 BETA=1m IS=1e-6",
        ),
        "J" => (
            1.0,
            format!("VG g 0 0\nJ1 p g 0 mm M={m}"),
            "NJF(VTO=-2 BETA=1m",
        ),
        _ => unreachable!(),
    };
    Netlist::parse(&format!(
        "Semiconductor flicker\nVP p 0 {}\n{device}\n.model mm {model} KF={kf} AF={af})\n.options GMIN=0\n.end\n",
        if zero { 0.0 } else { bias },
    )).unwrap()
}

#[test]
fn semiconductor_flicker_preserves_signed_exponents_floor_and_multiplicity() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
        config.convergence_config.gmin_target = 0.0;
        config.convergence_config.junction_gmin_target = 0.0;
        let engine = Engine::new(config);
        let frequencies = [1e3_f64, 1e4];
        for family in ["D", "Q", "J", "JR"] {
            for zero in [false, true] {
                let dc = engine
                    .run_dc_op(&semiconductor_flicker_deck(family, 1.0, 0.0, 1.0, zero))
                    .unwrap();
                let current = dc.branch_currents[dc
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("VP"))
                    .unwrap()]
                .abs()
                .max(1e-38);
                let white = engine
                    .run_port_noise_correlation_with_abort(
                        &semiconductor_flicker_deck(family, 1.0, 0.0, 1.0, zero),
                        &["VP".into()],
                        &frequencies,
                        300.15,
                        &rspice_core::NoAbort,
                    )
                    .unwrap();
                for af in [-1.0, 0.0, 0.5, 3.0] {
                    for m in [1.0, 4.0, 1e-200] {
                        let deck = semiconductor_flicker_deck(family, m, 1e20, af, zero);
                        let noise = engine
                            .run_port_noise_correlation_with_abort(
                                &deck,
                                &["VP".into()],
                                &frequencies,
                                300.15,
                                &rspice_core::NoAbort,
                            )
                            .unwrap_or_else(|error| {
                                panic!("{dialect:?} {family} zero={zero} AF={af} M={m:e}: {error}")
                            });
                        for ((row, white), frequency) in noise.iter().zip(&white).zip(frequencies) {
                            // dionoise.c, bjtnoise.c, jfetnoi.c: independent
                            // copies contribute M times the one-copy spectrum.
                            let expected = (white.current_correlation[0][0].re
                                + 1e20 * current.powf(af) / frequency)
                                * m;
                            let actual = row.current_correlation[0][0].re;
                            assert!(expected > 0.0 && expected.is_finite());
                            assert!(
                                (actual - expected).abs() <= expected * 2e-8,
                                "{dialect:?} {family} zero={zero} AF={af} M={m:e} f={frequency}: {actual:e} vs {expected:e}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn semiconductor_flicker_rejects_invalid_active_controls() {
    for family in ["D", "Q", "J"] {
        for (name, value) in [
            ("KF", -1.0),
            ("KF", f64::INFINITY),
            ("KF", f64::NAN),
            ("AF", f64::INFINITY),
            ("AF", f64::NAN),
        ] {
            let mut deck = semiconductor_flicker_deck(family, 1.0, 1e-12, 1.0, false);
            deck.models[0]
                .params
                .iter_mut()
                .find(|(key, _)| key == name)
                .unwrap()
                .1 = value;
            let error = Engine::default()
                .run_port_noise_correlation_with_abort(
                    &deck,
                    &["VP".into()],
                    &[1e3],
                    300.15,
                    &rspice_core::NoAbort,
                )
                .expect_err("invalid authored controls must not disappear");
            assert!(
                error.to_string().contains(name),
                "{family} {name}={value}: {error}"
            );
        }
        // Disabled flicker does not consume AF, even if it is non-finite.
        let mut deck = semiconductor_flicker_deck(family, 1.0, 0.0, 1.0, false);
        deck.models[0]
            .params
            .iter_mut()
            .find(|(key, _)| key == "AF")
            .unwrap()
            .1 = f64::NAN;
        Engine::default()
            .run_port_noise_correlation_with_abort(
                &deck,
                &["VP".into()],
                &[1e3],
                300.15,
                &rspice_core::NoAbort,
            )
            .unwrap();
    }
}

#[test]
fn semiconductor_flicker_retains_coefficients_outside_f64_range() {
    let mut config = SimulationConfig::default();
    config.convergence_config.gmin_target = 0.0;
    config.convergence_config.junction_gmin_target = 0.0;
    let engine = Engine::new(config);
    for family in ["D", "Q", "J"] {
        for (kf, m, af, frequency, expected) in [
            (1e308, 5.0, 0.0, 1e4, 5e304),
            (
                f64::from_bits(1),
                1e-20,
                -10.0,
                1e20,
                f64::from_bits(1) * 1e300 * 1e40,
            ),
        ] {
            let deck = semiconductor_flicker_deck(family, m, kf, af, true);
            let noise = engine
                .run_port_noise_correlation_with_abort(
                    &deck,
                    &["VP".into()],
                    &[frequency],
                    300.15,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            let actual = noise[0].current_correlation[0][0].re;
            assert!(
                (actual - expected).abs() < expected * 2e-12,
                "{family}: {actual:e} vs {expected:e}"
            );
        }
    }
}

#[test]
fn semiconductor_flicker_frequency_extension_preserves_signed_ef() {
    let mut config = SimulationConfig::default();
    config.convergence_config.gmin_target = 0.0;
    config.convergence_config.junction_gmin_target = 0.0;
    let engine = Engine::new(config);
    for family in ["Q", "J"] {
        for ef in [-2.0, 0.0, 1.5, f64::NAN, f64::INFINITY] {
            let mut deck = semiconductor_flicker_deck(family, 4.0, 1e-12, 0.0, true);
            deck.models[0].params.push(("EF".into(), ef));
            let noise = engine.run_port_noise_correlation_with_abort(
                &deck,
                &["VP".into()],
                &[1e3],
                300.15,
                &rspice_core::NoAbort,
            );
            if ef.is_finite() {
                let actual = noise.unwrap()[0].current_correlation[0][0].re;
                let expected = 4e-12 / 1e3_f64.powf(ef);
                assert!((actual - expected).abs() < expected * 2e-13);
            } else {
                let error = noise.expect_err("invalid EF must not default");
                assert!(error.to_string().contains("EF"), "{error}");
            }
        }
    }
}

#[test]
#[allow(clippy::excessive_precision)] // Preserve the reference simulator output.
fn legacy_bjt_private_noise_matches_ngspice_spectra() {
    use rspice_core::config::SpiceDialect;
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    let frequencies = [1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9];
    // ngspice46, warning-free decks, native constants, TEMP=TNOM=27 C.
    // Rows contain voltage-noise amplitudes RB, IB, IC, FN and total.
    let references = [
        (
            0.6,
            [
                [
                    1.45835369555683571e-08,
                    4.77020120440513412e-09,
                    1.51985965955829115e-08,
                    2.66481156704834749e-07,
                    2.69699817573397112e-07,
                ],
                [
                    1.45834747507604178e-08,
                    4.77018088751242284e-09,
                    1.51985345401757767e-08,
                    8.42683819590839080e-08,
                    9.39517445573075686e-08,
                ],
                [
                    1.45772582709423545e-08,
                    4.76815050565130629e-09,
                    1.51923330475881555e-08,
                    2.66366597055764096e-08,
                    4.93337784903671384e-08,
                ],
                [
                    1.39929560818041036e-08,
                    4.57731582162920218e-09,
                    1.46099613624188065e-08,
                    8.08612937539054824e-09,
                    4.06846532003670419e-08,
                ],
                [
                    4.64907480021584599e-09,
                    1.53039909520825017e-09,
                    5.67762665835209283e-09,
                    8.54937776491514551e-10,
                    1.36920612611850220e-08,
                ],
                [
                    1.52116447943927008e-10,
                    1.08233598155512314e-10,
                    2.06061859005888532e-09,
                    1.91201767925639399e-11,
                    2.32171960170999119e-09,
                ],
                [
                    2.81982981585604505e-10,
                    2.78795033220673499e-12,
                    3.01437795880345936e-10,
                    1.55745260530310558e-13,
                    4.41791209160966918e-10,
                ],
            ],
        ),
        (
            0.75,
            [
                [
                    6.74718378185420759e-11,
                    3.68905786953502420e-10,
                    1.98389529720041548e-10,
                    2.06084474448779450e-08,
                    2.06145615885095139e-08,
                ],
                [
                    6.74718347037219541e-11,
                    3.68905773951455690e-10,
                    1.98389585708916467e-10,
                    6.51696306687945869e-09,
                    6.53627195125713711e-09,
                ],
                [
                    6.74715232233158573e-11,
                    3.68904473753616369e-10,
                    1.98395184476705292e-10,
                    2.06083740846548353e-09,
                    2.12110701905097846e-09,
                ],
                [
                    6.74403911123387412e-11,
                    3.68774522362398757e-10,
                    1.98953867852339503e-10,
                    6.51464442125569491e-10,
                    8.22511804265781525e-10,
                ],
                [
                    6.44780771733106248e-11,
                    3.56425525906296973e-10,
                    2.45567362463083289e-10,
                    1.99112537087381766e-10,
                    5.46635482886592345e-10,
                ],
                [
                    3.54361973885330582e-11,
                    1.25348094878078312e-10,
                    5.43929623161296082e-10,
                    2.21435651731391098e-11,
                    5.71739754126798757e-10,
                ],
                [
                    1.56126640340755819e-10,
                    5.50117323294929042e-12,
                    2.30547836284465098e-10,
                    3.07315969187260670e-13,
                    2.82871155248379438e-10,
                ],
            ],
        ),
    ];
    for (bias, reference) in references {
        for (kind, p) in [("NPN", 1.0), ("PNP", -1.0)] {
            let deck = Netlist::parse(&format!(
                "Private BJT noise\nVCC supply 0 {}\nRL supply c 1000\nVB drive 0 {} AC 1\nRIN drive b 100\nQ1 c b 0 qm AREA=2 M=3\n.model qm {kind}(IS=1e-14 BF=100 VAF=50 RB=120 RBM=20 IRB=1e-5 CJE=2p CJC=3p XCJC=.35 TF=2n KF=1e-12 AF=1 SUBS=1)\n.options GMIN=0 RELTOL=1e-10 ABSTOL=1e-18\n.temp 27\n.end", p * 5.0, p * bias,
            )).unwrap();
            let noise = engine
                .run_noise_named_with_input_source_and_abort(
                    &deck,
                    "c",
                    None,
                    "VB",
                    &frequencies,
                    300.15,
                    &NoAbort,
                )
                .unwrap_or_else(|error| panic!("{kind} bias={bias}: {error}"));
            for (point, reference) in noise.iter().zip(reference) {
                for (index, mechanism) in ["RB", "IB", "IC", "FN"].iter().enumerate() {
                    let density: f64 = point
                        .contributions
                        .iter()
                        .filter(|source| {
                            source.identity.device.eq_ignore_ascii_case("Q1")
                                && source.identity.mechanism.as_deref() == Some(mechanism)
                        })
                        .map(|source| source.output_contribution)
                        .sum();
                    let expected = reference[index] * reference[index];
                    assert!(
                        (density / expected - 1.0).abs() < 5e-5,
                        "{kind} bias={bias} f={} {mechanism}: {density:e} vs {expected:e}",
                        point.frequency
                    );
                }
                assert!((point.output_noise_density / reference[4].powi(2) - 1.0).abs() < 5e-5);
            }
        }
    }
}

#[test]
fn legacy_bjt_base_noise_matches_explicit_network_and_port_correlation() {
    use rspice_core::config::SpiceDialect;
    let frequencies = [1e3, 1e5, 1e7, 1e9];
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for (kind, rbm) in [("NPN", 0), ("PNP", 20), ("NPN", 120)] {
            let model = format!(
                "Q1 c b 0 qm AREA=2 M=3\n.model qm {kind}(IS=0 RB=120 RBM={rbm} CJE=1n MJE=0 CJC=2n MJC=0 XCJC=1 SUBS=1)"
            );
            let equivalent = "RB b bi 20\nCBE bi 0 6n\nCBC bi c 12n";
            for temperature in [233.15, 343.15] {
                let make = |body: &str, sources: &str| {
                    Netlist::parse(&format!(
                        "Passive BJT noise\n{sources}\n{body}\n.options GMIN=0\n.end"
                    ))
                    .unwrap()
                };
                let sources = "VB b 0 0 AC 1\nVC c 0 0";
                let actual = engine
                    .run_port_noise_correlation_with_abort(
                        &make(&model, sources),
                        &["VB".into(), "VC".into()],
                        &frequencies,
                        temperature,
                        &rspice_core::NoAbort,
                    )
                    .unwrap();
                let expected = engine
                    .run_port_noise_correlation_with_abort(
                        &make(equivalent, sources),
                        &["VB".into(), "VC".into()],
                        &frequencies,
                        temperature,
                        &rspice_core::NoAbort,
                    )
                    .unwrap();
                for (a, b) in actual.iter().zip(&expected) {
                    for (row_a, row_b) in a.current_correlation.iter().zip(&b.current_correlation) {
                        for (a, b) in row_a.iter().zip(row_b) {
                            assert!(
                                (a - b).norm() <= b.norm() * 1e-9 + 1e-35,
                                "{dialect:?} {kind} RBM={rbm} T={temperature}: {a:?} vs {b:?}"
                            );
                        }
                    }
                }
                let sources = "VIN drive 0 0 AC 1\nRS drive b 1000\nVC c 0 0";
                let actual = engine
                    .run_noise_named_with_input_source_and_abort(
                        &make(&model, sources),
                        "b",
                        None,
                        "VIN",
                        &frequencies,
                        temperature,
                        &NoAbort,
                    )
                    .unwrap();
                let expected = engine
                    .run_noise_named_with_input_source_and_abort(
                        &make(equivalent, sources),
                        "b",
                        None,
                        "VIN",
                        &frequencies,
                        temperature,
                        &NoAbort,
                    )
                    .unwrap();
                for (a, b) in actual.iter().zip(expected) {
                    assert!((a.output_noise_density / b.output_noise_density - 1.0).abs() < 1e-9);
                }
            }
        }
    }
}

#[test]
fn legacy_private_resistor_noise_matches_full_port_covariance() {
    use rspice_core::config::SpiceDialect;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
        config.convergence_config.gmin_target = 0.0;
        config.convergence_config.junction_gmin_target = 0.0;
        let engine = Engine::new(config);
        for (kind, subs) in [("NPN", 1), ("PNP", -1)] {
            // Xyce's level-1 BJT has no SUBS: its substrate junction always
            // joins the collector. ngspice puts it on the base when SUBS=-1.
            let lateral = subs != 1 && !matches!(dialect, SpiceDialect::Xyce);
            for substrate_only in [false, true] {
                let (resistances, reference, mechanisms) = if substrate_only {
                    let connection = if lateral { "b" } else { "c" };
                    (
                        "RS=90",
                        format!("RS s si 15\nCBE b e 6n\nCBC b c 12n\nCS si {connection} 18n"),
                        vec!["RS"],
                    )
                } else {
                    let connection = if lateral { "bi" } else { "ci" };
                    (
                        "RCX=60 RCI=120 RBX=50 RBI=70 RE=30 RS=90",
                        format!(
                            "RC c ci 30\nRB b bi 20\nRE e ei 5\nRS s si 15\nCBE bi ei 6n\nCBC bi ci 3n\nCBX b ci 9n\nCS si {connection} 18n"
                        ),
                        vec!["RC", "RB", "RE", "RS"],
                    )
                };
                let model = format!(
                    "Q1 c b e s qm AREA=2 M=3\n.model qm {kind}(LEVEL=1 IS=0 {resistances} CJE=1n CJC=2n CJS=3n MJE=0 MJC=0 MJS=0 XCJC=.25 SUBS={subs})"
                );
                let make = |body: &str, sources: &str| {
                    Netlist::parse(&format!("Private resistor noise\n{sources}\n{body}\n.end"))
                        .unwrap()
                };
                let sources = "VB b 0 0 AC 1\nVC c 0 0\nVE e 0 0\nVS s 0 0";
                let ports = ["VB", "VC", "VE", "VS"].map(String::from);
                let frequencies = [1e3, 1e6, 1e9];
                for temperature in [233.15, 343.15] {
                    let actual = engine
                        .run_port_noise_correlation_with_abort(
                            &make(&model, sources),
                            &ports,
                            &frequencies,
                            temperature,
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    let expected = engine
                        .run_port_noise_correlation_with_abort(
                            &make(&reference, sources),
                            &ports,
                            &frequencies,
                            temperature,
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    for (a, b) in actual.iter().zip(expected) {
                        for (row_a, row_b) in
                            a.current_correlation.iter().zip(b.current_correlation)
                        {
                            for (a, b) in row_a.iter().zip(row_b) {
                                assert!(
                                    (*a - b).norm() < b.norm() * 1e-9 + 1e-34,
                                    "{dialect:?} {kind} substrate_only={substrate_only} T={temperature}: {a:?} vs {b:?}"
                                );
                            }
                        }
                    }
                    let sources =
                        "VIN drive 0 0 AC 1\nRIN drive b 1000\nVC c 0 0\nVE e 0 0\nVS s 0 0";
                    let actual = engine
                        .run_noise_named_with_input_source_and_abort(
                            &make(&model, sources),
                            "b",
                            None,
                            "VIN",
                            &frequencies,
                            temperature,
                            &NoAbort,
                        )
                        .unwrap();
                    let expected = engine
                        .run_noise_named_with_input_source_and_abort(
                            &make(&reference, sources),
                            "b",
                            None,
                            "VIN",
                            &frequencies,
                            temperature,
                            &NoAbort,
                        )
                        .unwrap();
                    for (a, b) in actual.iter().zip(expected) {
                        assert!(
                            (a.output_noise_density / b.output_noise_density - 1.0).abs() < 1e-9
                        );
                        for mechanism in &mechanisms {
                            let actual: f64 = a
                                .contributions
                                .iter()
                                .filter(|s| {
                                    s.identity.device.eq_ignore_ascii_case("Q1")
                                        && s.identity.mechanism.as_deref() == Some(mechanism)
                                })
                                .map(|s| s.output_contribution)
                                .sum();
                            let expected: f64 = b
                                .contributions
                                .iter()
                                .filter(|s| s.identity.device.eq_ignore_ascii_case(mechanism))
                                .map(|s| s.output_contribution)
                                .sum();
                            assert!(
                                (actual - expected).abs() < expected.abs() * 1e-9 + 1e-34,
                                "{dialect:?} {kind} {mechanism}: {actual:e} vs {expected:e}"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// VBIC's substrate resistance and parasitic transport current are noise
/// sources wherever the substrate network exists. LTspice and Xyce count both
/// in the spectrum and in its total; ngspice-46 integrates them too, though
/// its printed density leaves them out. RBP's own noise now sits across RBP,
/// where it reaches the output through the parasitic transistor; ngspice-47
/// and LTspice 26.1 misplace it on the RE nodes, so both totals are compared
/// with RBP left out on both sides. Over 1 kHz to 100 MHz ngspice-47
/// integrates 2.48600004e-4 V of output noise, 4.91001416e-7 V of it RBP's
/// (`ngspice_con -b`, `.noise ... 1`, `onoise_total`, `onoise_total_q1_rbp`):
/// 2.4859952e-4 V without it. The input-referred total is the integral of the
/// input-referred spectrum, 1.25239891e-4 V in LTspice 26.1 (`.meas noise
/// INTEG V(inoise)`), of which RBP's `v(Q1.rbp)/gain` integrates to
/// 2.38446e-7 V: 1.2523966e-4 V without it. ngspice-46 prints 1.292646e-4 V
/// because it refers the lower end of each interval through the upper end's
/// gain.
#[test]
fn vbic_substrate_noise_reaches_the_integrated_totals() {
    let netlist = Netlist::parse(
        "VBIC noise scale
V1 R3_P 0 5
V2 V2_P 0 5 AC 1
C1 R3_N V2_P 1n
R4 R3_N 0 100k
Q1 VOUT R3_N Q1_E N1 M=2
R1 R3_P VOUT 100k
R2 Q1_E 0 10k
R3 R3_P R3_N 500k
.MODEL N1 NPN LEVEL=4
+ IS=1e-16 IBEI=1e-18 IBEN=5e-15 IBCI=2e-17 IBCN=5e-15 ISP=1e-15 RCX=10
+ RCI=60 RBX=10 RBI=40 RE=2 RS=20 RBP=40 VEF=10 VER=4 IKF=2e-3 ITF=8e-2
+ XTF=20 IKR=2e-4 IKP=2e-4 CJE=1e-13 CJC=2e-14 CJEP=1e-13 CJCP=4e-13 VO=2
+ GAMM=2e-11 HRCF=2 QCO=1e-12 AVC1=2 AVC2=15 TF=10e-12 TR=100e-12 TD=2e-11
+ RTH=300 KFN=10e-15 AFN=1 BFN=1
.end
",
    )
    .expect("deck parses");
    let frequencies: Vec<f64> = (0..=125)
        .map(|point| 1.0e3 * 10.0_f64.powf(f64::from(point) / 25.0))
        .collect();
    let results = Engine::new(SimulationConfig::default())
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "vout",
            None,
            "v2",
            &frequencies,
            300.15,
            &NoAbort,
        )
        .expect("noise analysis runs");
    let is_rbp = |contribution: &rspice_core::analysis::NoiseContribution| {
        contribution.identity.device.eq_ignore_ascii_case("q1")
            && contribution
                .identity
                .mechanism
                .as_deref()
                .is_some_and(|mechanism| mechanism.eq_ignore_ascii_case("RBP"))
    };
    assert!(
        results
            .iter()
            .all(|result| result.contributions.iter().any(is_rbp)),
        "Q1 reports its RBP thermal noise at every frequency"
    );
    let mut without_rbp = results.clone();
    for result in &mut without_rbp {
        result
            .contributions
            .retain(|contribution| !is_rbp(contribution));
    }
    let integrated = IntegratedNoise::new(results);
    let without_rbp = IntegratedNoise::new(without_rbp);
    for (label, actual, reference, tolerance) in [
        (
            "output without RBP",
            without_rbp.total_output_noise(),
            2.4859952e-4,
            1.0e-5,
        ),
        (
            "input without RBP",
            without_rbp.total_input_referred_noise(),
            1.2523966e-4,
            5.0e-4,
        ),
    ] {
        assert!(
            ((actual - reference) / reference).abs() <= tolerance,
            "{label} noise {actual:.7e}, reference {reference:.7e}"
        );
    }
    let mechanisms: Vec<String> = integrated
        .contribution_summary()
        .into_iter()
        .filter(|contribution| contribution.device_name.eq_ignore_ascii_case("q1"))
        .map(|contribution| contribution.mechanism)
        .collect();
    // The parasitic transport current is exactly zero at this bias, so only
    // the substrate resistance shows up as a mechanism of its own.
    assert!(
        mechanisms.iter().any(|name| name == "RS"),
        "RS in {mechanisms:?}"
    );
}
