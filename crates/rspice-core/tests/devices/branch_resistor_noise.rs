use rspice_core::NoAbort;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::{IntegratedNoise, NoiseSourceType};
use rspice_core::constants::K_BOLTZMANN;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

const TEMPERATURE: f64 = 300.15;

fn parse_resistor(resistance: &str, controls: &str, branch_form: bool) -> Netlist {
    let tolerance = if branch_form { "1" } else { "0" };
    Netlist::parse(&format!(
        "branch-form resistor noise\n\
         RAuth out 0 {resistance} {controls}\n\
         .options device zeroresistancetol={tolerance}\n\
         .end\n"
    ))
    .expect("resistor noise deck parses")
}

fn ordinary(netlist: &Netlist, frequency: f64) -> rspice_core::analysis::NoiseResult {
    let engine = Engine::new(SimulationConfig::default());
    let output = engine
        .build_circuit(netlist)
        .expect("noise circuit builds")
        .get_node_by_name("out")
        .expect("output node exists");
    engine
        .run_noise_ports_with_abort(netlist, output, None, &[frequency], TEMPERATURE, &NoAbort)
        .expect("ordinary noise solves")
        .remove(0)
}

fn pnoise(netlist: &Netlist, frequency: f64) -> rspice_core::engine::PnoiseAnalysisResult {
    Engine::new(SimulationConfig::default())
        .run_pnoise(netlist, 1.0e6, &[frequency], "out", None, None, 0)
        .expect("driven pnoise solves")
}

fn assert_relative(actual: f64, expected: f64, tolerance: f64, label: &str) {
    assert!(actual.is_finite(), "{label} is non-finite: {actual:e}");
    let relative = ((actual - expected) / expected).abs();
    assert!(
        relative <= tolerance,
        "{label}: actual={actual:.17e}, expected={expected:.17e}, relative={relative:.3e}"
    );
}

#[test]
fn branch_form_thermal_noise_matches_nodal_and_preserves_authored_identity() {
    let resistance = 0.6;
    let branch = parse_resistor("0.6", "", true);
    let nodal = parse_resistor("0.6", "", false);
    let expected = 4.0 * K_BOLTZMANN * TEMPERATURE * resistance;

    let ordinary_branch = ordinary(&branch, 1.0e3);
    let ordinary_nodal = ordinary(&nodal, 1.0e3);
    assert_relative(
        ordinary_branch.output_noise_density,
        expected,
        2.0e-12,
        "branch ordinary 4kTR",
    );
    assert_eq!(
        ordinary_branch.output_noise_density.to_bits(),
        ordinary_nodal.output_noise_density.to_bits(),
        "equivalent nodal and branch topologies must publish identical thermal noise"
    );
    let contributor = ordinary_branch
        .contributions
        .iter()
        .find(|source| source.identity.device.eq_ignore_ascii_case("RAuth"))
        .expect("authored branch resistor contributor is retained");
    assert_eq!(contributor.identity.mechanism, None);
    assert_eq!(contributor.noise_type, NoiseSourceType::Thermal);

    let periodic_branch = pnoise(&branch, 1.0e3);
    let periodic_nodal = pnoise(&nodal, 1.0e3);
    assert_relative(
        periodic_branch.output_noise[0],
        expected,
        2.0e-12,
        "branch pnoise 4kTR",
    );
    assert_relative(
        periodic_branch.output_noise[0],
        periodic_nodal.output_noise[0],
        2.0e-12,
        "branch/nodal pnoise parity",
    );
    assert!(
        periodic_branch
            .contributors
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("RAuth thermal"))
    );
}

#[test]
fn sensed_branch_noise_matches_a_series_meter_and_obeys_kcl() {
    let frequencies = [1., 2.];
    let thermal = 4. * K_BOLTZMANN * TEMPERATURE * 1000.;
    for flicker in [0., 1e-16] {
        for reverse in [false, true] {
            let run = |meter, sum| {
                let other = if meter { "n" } else { "0" };
                let ends = if reverse {
                    format!("{other} in")
                } else {
                    format!("in {other}")
                };
                let sense = if meter { "VSENSE n 0 0" } else { "" };
                let branch = match (meter, reverse) {
                    (true, _) => "I(VSENSE)",
                    (false, true) => "-I(R1)",
                    (false, false) => "I(R1)",
                };
                let extra = if sum { "+I(V1)" } else { "" };
                let netlist = Netlist::parse(&format!(
                    "physical resistor current\n\
                     V1 in 0 DC 1 AC 1\n\
                     R1 {ends} RM 1k\n\
                     .model RM R (KF={flicker:e} AF=2 EF=1)\n\
                     {sense}\n\
                     B1 out 0 V={{1k*({branch}{extra})}}\n\
                     R2 out 0 1k noisy=0\n\
                     .end\n"
                ))
                .unwrap();
                Engine::default()
                    .run_noise_named_with_input_source_and_abort(
                        &netlist,
                        "out",
                        None,
                        "V1",
                        &frequencies,
                        TEMPERATURE,
                        &NoAbort,
                    )
                    .unwrap()
            };
            let direct = run(false, false);
            let metered = run(true, false);
            let balanced = run(false, true);
            for (i, f) in frequencies.into_iter().enumerate() {
                let expected = (thermal + flicker / f).sqrt();
                for result in [&direct[i], &metered[i]] {
                    assert_relative(
                        result.output_noise_rms(),
                        expected,
                        1e-10,
                        "spectral amplitude",
                    );
                    assert!(
                        result
                            .contributions
                            .iter()
                            .all(|c| c.identity.device == "R1")
                    );
                }
                assert!(balanced[i].output_noise_rms() <= 1e-16);
            }
            let integral = IntegratedNoise::new(direct).total_output_noise();
            assert_relative(
                integral,
                IntegratedNoise::new(metered).total_output_noise(),
                1e-10,
                "integrated RMS",
            );
            if flicker == 0. {
                assert_relative(integral, thermal.sqrt(), 1e-10, "one-hertz bandwidth");
            }
        }
    }
}

#[test]
fn exact_zero_ohm_branch_is_an_ideal_constraint_with_no_noise_source() {
    let netlist = parse_resistor("0", "NOISY=1", true);
    let ordinary = ordinary(&netlist, 1.0e3);
    assert_eq!(ordinary.output_noise_density, 0.0);
    assert!(
        ordinary
            .contribution_catalog
            .iter()
            .all(|identity| !identity.device.eq_ignore_ascii_case("RAuth")),
        "an ideal zero-ohm branch has no finite resistor-noise mechanism"
    );
    assert!(ordinary.contributions.is_empty());

    let periodic = pnoise(&netlist, 1.0e3);
    assert_eq!(periodic.output_noise[0], 0.0);
    assert!(periodic.contributors.is_empty());
    assert!(periodic.converged);
}

#[test]
fn exact_resistor_branch_current_orientation_matches_vpos_minus_vneg_over_r() {
    let netlist = Netlist::parse(
        "exact resistor branch orientation\n\
         VBIAS in 0 1\n\
         RAuth in 0 0.5\n\
         CSTATE in 0 1p\n\
         D1 in 0 DM\n\
         .model DM D (IS=1e-12)\n\
         .options device zeroresistancetol=1\n\
         .end\n",
    )
    .expect("HB branch-orientation deck parses");
    let analysis = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, HbConfig::new(1.0e6).with_harmonics(1))
        .expect("nonlinear exact-MNA HB solves");
    let branch = analysis
        .result
        .mna_branch_currents
        .iter()
        .find(|branch| branch.device_name.eq_ignore_ascii_case("RAuth"))
        .expect("HB retains the resistor branch current");
    assert_eq!(branch.coefficients[0].im, 0.0);
    assert_relative(
        branch.coefficients[0].re,
        2.0,
        2.0e-12,
        "positive-terminal resistor branch current",
    );
}

#[test]
fn branch_and_nodal_pnoise_use_the_same_ac_override_for_source_and_operator() {
    let deck = |branch_form| {
        let tolerance = if branch_form { "1" } else { "0" };
        Netlist::parse(&format!(
            "resistor AC override noise\n\
             RAuth out 0 0.6 AC=1.2\n\
             .options device zeroresistancetol={tolerance}\n\
             .end\n"
        ))
        .expect("AC override deck parses")
    };
    let expected = 4.0 * K_BOLTZMANN * TEMPERATURE * 1.2;
    let nodal = deck(false);
    let branch = deck(true);
    assert_relative(
        ordinary(&nodal, 1.0e3).output_noise_density,
        expected,
        2.0e-12,
        "nodal ordinary AC override",
    );
    assert_relative(
        ordinary(&branch, 1.0e3).output_noise_density,
        expected,
        2.0e-12,
        "branch ordinary AC override",
    );
    let nodal_pnoise = pnoise(&nodal, 1.0e3).output_noise[0];
    let branch_pnoise = pnoise(&branch, 1.0e3).output_noise[0];
    assert_relative(nodal_pnoise, expected, 2.0e-12, "nodal pnoise AC override");
    assert_eq!(
        branch_pnoise.to_bits(),
        nodal_pnoise.to_bits(),
        "branch and nodal PNoise must use AC resistance in both source law and lifted operator"
    );
}

#[test]
fn branch_form_noise_honors_quiet_dtemp_and_absolute_temp_precedence() {
    for branch_form in [false, true] {
        let quiet = parse_resistor("0.6", "NOISY=0", branch_form);
        let ordinary_quiet = ordinary(&quiet, 1.0e3);
        assert_eq!(ordinary_quiet.output_noise_density, 0.0);
        assert!(ordinary_quiet.contributions.is_empty());
        let periodic_quiet = pnoise(&quiet, 1.0e3);
        assert_eq!(periodic_quiet.output_noise[0], 0.0);
        assert!(periodic_quiet.contributors.is_empty());

        let dtemp = parse_resistor("0.6", "DTEMP=150", branch_form);
        let expected_dtemp = 4.0 * K_BOLTZMANN * (TEMPERATURE + 150.0) * 0.6;
        assert_relative(
            ordinary(&dtemp, 1.0e3).output_noise_density,
            expected_dtemp,
            2.0e-12,
            "ordinary DTEMP",
        );
        assert_relative(
            pnoise(&dtemp, 1.0e3).output_noise[0],
            expected_dtemp,
            2.0e-12,
            "pnoise DTEMP",
        );
    }

    let make_absolute = |branch_form| {
        let tolerance = if branch_form { "1" } else { "0" };
        Netlist::parse(&format!(
            "absolute branch resistor temperature\n\
             RAuth out 0 RM 0.6 TEMP=27 DTEMP=900\n\
             .model RM R (TNOM=100)\n\
             .options device zeroresistancetol={tolerance}\n\
             .end\n"
        ))
        .expect("absolute TEMP deck parses")
    };
    let expected_absolute = 4.0 * K_BOLTZMANN * TEMPERATURE * 0.6;
    for branch_form in [false, true] {
        let netlist = make_absolute(branch_form);
        assert_relative(
            ordinary(&netlist, 1.0e3).output_noise_density,
            expected_absolute,
            2.0e-12,
            "ordinary absolute TEMP",
        );
        assert_relative(
            pnoise(&netlist, 1.0e3).output_noise[0],
            expected_absolute,
            2.0e-12,
            "pnoise absolute TEMP",
        );
    }
}

#[test]
fn resistor_flicker_preserves_signed_exponents_and_zero_current_contract() {
    for branch_form in [false, true] {
        let tolerance = if branch_form { 10 } else { 0 };
        for af in [-1.0_f64, 0.0, 1.0] {
            for ef in [-1.0_f64, 0.0, 1.0] {
                for voltage in [0.0_f64, 2.0] {
                    let deck = Netlist::parse(&format!("Signed resistor flicker\nVP p 0 {voltage}\nR1 p 0 RM 1\n.model RM R(KF=1 AF={af} EF={ef})\n.options device zeroresistancetol={tolerance}\n.end\n")).unwrap();
                    let result = Engine::default().run_port_noise_correlation_with_abort(
                        &deck,
                        &["VP".into()],
                        &[10.0],
                        TEMPERATURE,
                        &rspice_core::NoAbort,
                    );
                    if voltage == 0.0 && af < 0.0 {
                        assert!(result.is_err(), "zero-current negative AF is singular");
                    } else {
                        let expected =
                            voltage.powf(af) / 10.0_f64.powf(ef) + 4.0 * K_BOLTZMANN * TEMPERATURE;
                        assert_relative(
                            result.unwrap()[0].current_correlation[0][0].re,
                            expected,
                            2e-12,
                            "signed resistor noise law",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn resistor_flicker_geometry_uses_instance_presence_and_dimension_defaults() {
    for (instance, model, area) in [
        ("", "L=2u W=3u", 1.0),
        ("L=2u", "", 2e-11),
        ("W=3u", "", 3e-11),
        ("L=2u", "DEFW=3u", 6e-12),
        ("W=3u", "L=2u", 6e-12),
        ("L=2u W=3u", "SHORT=.25u NARROW=.5u", 3e-12),
        ("L=2 W=4", "LF=-1 WF=.5", 1.0),
    ] {
        for branch_form in [false, true] {
            let tolerance = if branch_form { 10 } else { 0 };
            let deck = Netlist::parse(&format!("Resistor noise geometry\nVP p 0 1\nR1 p 0 RM 1 {instance}\n.model RM R(KF=1e-6 AF=2 EF=1 {model})\n.options device zeroresistancetol={tolerance}\n.end\n")).unwrap();
            let actual = Engine::default()
                .run_port_noise_correlation_with_abort(
                    &deck,
                    &["VP".into()],
                    &[10.0],
                    TEMPERATURE,
                    &rspice_core::NoAbort,
                )
                .unwrap()[0]
                .current_correlation[0][0]
                .re;
            assert_relative(
                actual,
                1e-7 / area + 4.0 * K_BOLTZMANN * TEMPERATURE,
                2e-12,
                "resistor effective noise area",
            );
        }
    }
}

#[test]
fn resistor_flicker_rejects_malformed_active_controls() {
    for (name, value) in [
        ("KF", -1.0),
        ("KF", f64::NAN),
        ("AF", f64::NAN),
        ("EF", f64::INFINITY),
        ("LF", f64::NAN),
        ("WF", f64::INFINITY),
        ("SHORT", 2.0),
        ("NARROW", 2.0),
    ] {
        let mut deck = Netlist::parse(
            "Resistor invalid noise\nR1 out 0 RM 1 L=1 W=1\n.model RM R(KF=1 AF=2 EF=1)\n.end\n",
        )
        .unwrap();
        let model = deck
            .models
            .iter_mut()
            .find(|model| model.name.eq_ignore_ascii_case("RM"))
            .unwrap();
        model
            .params
            .retain(|(key, _)| !key.eq_ignore_ascii_case(name));
        model.params.push((name.into(), value));
        let error = Engine::default().build_circuit(&deck).unwrap_err();
        if name == "KF" && value.is_finite() {
            assert!(matches!(
                error,
                rspice_core::SimulationError::ParameterDomain(_)
            ));
        } else if !value.is_finite() {
            assert!(matches!(error, rspice_core::SimulationError::Circuit(_)));
        }
        let error = error.to_string();
        assert!(
            error.contains(name),
            "{name}={value} must be diagnosed: {error}"
        );
    }
    for controls in ["KF=\"bad\"", "KF=1 AF=\"bad\""] {
        let deck = Netlist::parse(&format!(
            "String noise controls\nR1 out 0 RM 1\n.model RM R({controls})\n.end\n"
        ))
        .unwrap();
        assert!(Engine::default().build_circuit(&deck).is_err());
    }
    let disabled = Netlist::parse("Disabled resistor noise\nR1 out 0 RM 1 L=1 W=1\n.model RM R(KF=0 AF=\"unused\" SHORT=2)\n.end\n").unwrap();
    assert!(
        Engine::default()
            .build_circuit(&disabled)
            .unwrap()
            .resistor_storage()
            .flicker[0]
            .is_none()
    );
}

#[test]
fn resistor_flicker_retains_coefficients_beyond_binary64() {
    // Direct KF/area or M^(1-AF) arithmetic loses range; the final port
    // current PSD remains finite and is dominated by the flicker mechanism.
    for (resistance, instance, model, frequency, flicker, conductance) in [
        (1.0, "M=1e300", "KF=1e-300 AF=2", 1e-300, 1e300, 1e300_f64),
        (1.0, "M=1e-200", "KF=1e200 AF=2", 1.0, 1.0, 1e-200),
        (
            1e200,
            "L=1e-100 W=1e-100",
            "KF=1e200 AF=2",
            1.0,
            1.0,
            1e-200,
        ),
        (
            1.0,
            "L=2 W=4",
            "KF=1 AF=2 LF=1e308 WF=-5e307",
            1.0,
            1.0,
            1.0,
        ),
    ] {
        let deck = Netlist::parse(&format!("Scaled resistor flicker\nVP p 0 1\nR1 p 0 RM {resistance} {instance}\n.model RM R({model})\n.end\n")).unwrap();
        let actual = Engine::default()
            .run_port_noise_correlation_with_abort(
                &deck,
                &["VP".into()],
                &[frequency],
                TEMPERATURE,
                &rspice_core::NoAbort,
            )
            .unwrap()[0]
            .current_correlation[0][0]
            .re;
        let expected = flicker + 4.0 * K_BOLTZMANN * TEMPERATURE * conductance;
        assert_relative(actual, expected, 2e-12, "scaled resistor port noise");
    }
}

#[test]
fn resistor_flicker_multiplicity_counts_independent_parallel_instances() {
    for af in [1.0_f64, 1.3, 2.0] {
        for multiplicity in [0.2, 5.0] {
            for branch_form in [false, true] {
                let tolerance = if branch_form { 10 } else { 0 };
                let deck = Netlist::parse(&format!(
                    "Parallel resistor flicker\nVP p 0 1.2\nR1 p 0 RM 0.6 M={multiplicity}\n.model RM R(KF=1e-6 AF={af} EF=.8)\n.options device zeroresistancetol={tolerance}\n.end\n"
                )).unwrap();
                let result = Engine::default()
                    .run_port_noise_correlation_with_abort(
                        &deck,
                        &["VP".into()],
                        &[10.0],
                        TEMPERATURE,
                        &rspice_core::NoAbort,
                    )
                    .unwrap();
                // Each parallel copy carries 2 A, with independent noise.
                let expected = multiplicity
                    * (1e-6 * 2.0_f64.powf(af) / 10.0_f64.powf(0.8)
                        + 4.0 * K_BOLTZMANN * TEMPERATURE / 0.6);
                assert_relative(
                    result[0].current_correlation[0][0].re,
                    expected,
                    2e-12,
                    "parallel resistor port noise",
                );
            }
        }
    }
}

#[test]
fn resistor_flicker_preserves_cancelling_power_laws() {
    for (voltage, resistance, af, frequency, ef, expected) in [
        (16.0, 1.0, 1e308, 256.0, 5e307, 1.0),
        (1.0, 10.0, 1e16, 0.01, 5e15, 1.5699254022704847),
    ] {
        for branch_form in [false, true] {
            let tolerance = if branch_form { 100 } else { 0 };
            let netlist = Netlist::parse(&format!(
                "Resistor cancelling flicker\nVP p 0 {voltage}\nR1 p 0 RM {resistance}\n\
                 .model RM R(KF=1 AF={af} EF={ef})\n.options device zeroresistancetol={tolerance}\n.end\n"
            )).unwrap();
            let result = Engine::default()
                .run_port_noise_correlation_with_abort(
                    &netlist,
                    &["VP".into()],
                    &[frequency],
                    TEMPERATURE,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            // Thermal noise is negligible here; both resistor forms must
            // preserve the independent exact-input power-law reference.
            let actual = result[0].current_correlation[0][0].re;
            assert!(
                (actual - expected).abs() < expected * 1e-13,
                "branch={branch_form} I={} AF={af:e}: {actual:e} vs {expected:e}",
                voltage / resistance
            );
        }
    }
}

#[test]
fn branch_form_ordinary_flicker_uses_exact_branch_current_and_matches_nodal() {
    let deck = |branch_form| {
        let tolerance = if branch_form { "1" } else { "0" };
        Netlist::parse(&format!(
            "branch resistor flicker parity\n\
             VBIAS in 0 1\n\
             RAuth in out RM 0.6\n\
             RLOAD out 0 10\n\
             .model RM R (KF=1e-12 AF=1.3 EF=0.8)\n\
             .options device zeroresistancetol={tolerance}\n\
             .end\n"
        ))
        .expect("flicker parity deck parses")
    };
    let branch = ordinary(&deck(true), 10.0);
    let nodal = ordinary(&deck(false), 10.0);
    let flicker = |result: &rspice_core::analysis::NoiseResult| {
        result
            .contributions
            .iter()
            .find(|source| {
                source.identity.device.eq_ignore_ascii_case("RAuth")
                    && source
                        .identity
                        .mechanism
                        .as_deref()
                        .is_some_and(|name| name.eq_ignore_ascii_case("FN"))
            })
            .expect("resistor FN contributor exists")
            .output_contribution
    };
    assert_relative(
        flicker(&branch),
        flicker(&nodal),
        2.0e-12,
        "branch/nodal resistor flicker",
    );
}

#[test]
fn branch_form_extreme_resistance_preserves_representable_subnormal_output_noise() {
    let resistance = 1.0e-300;
    let expected = 4.0 * K_BOLTZMANN * TEMPERATURE * resistance;
    assert!(expected > 0.0 && expected < f64::MIN_POSITIVE);
    for branch_form in [false, true] {
        let tolerance = if branch_form { "1e-299" } else { "0" };
        let netlist = Netlist::parse(&format!(
            "extreme branch resistor noise\n\
             RAuth out 0 1e-300\n\
             .options device zeroresistancetol={tolerance}\n\
             .end\n"
        ))
        .expect("extreme deck parses");
        assert_relative(
            ordinary(&netlist, 1.0e3).output_noise_density,
            expected,
            5.0e-4,
            "ordinary subnormal 4kTR",
        );
        assert_relative(
            pnoise(&netlist, 1.0e3).output_noise[0],
            expected,
            5.0e-4,
            "pnoise subnormal 4kTR",
        );
    }
}

#[test]
fn pnoise_scales_an_overflowing_elementary_density_while_ordinary_noise_refuses_precisely() {
    let temperature = 1.0e20;
    let resistance = 1.0e-320;
    let expected = 4.0 * K_BOLTZMANN * temperature * resistance;
    assert!(expected > 0.0 && expected.is_finite());
    assert!((4.0 * K_BOLTZMANN * temperature / resistance).is_infinite());
    let netlist = Netlist::parse(
        "overflowing elementary branch density\n\
         RAuth out 0 1e-320\n\
         .options device zeroresistancetol=1e-319\n\
         .end\n",
    )
    .expect("overflow-density deck parses");
    let engine = Engine::new(SimulationConfig {
        temperature,
        ..SimulationConfig::default()
    });
    let output = engine
        .build_circuit(&netlist)
        .expect("overflow-density circuit builds")
        .get_node_by_name("out")
        .expect("output node exists");
    let error = engine
        .run_noise_ports_with_abort(&netlist, output, None, &[1.0e3], temperature, &NoAbort)
        .expect_err("ordinary NoiseSource density cannot materialize infinity");
    let message = error.to_string().to_ascii_lowercase();
    assert!(
        message.contains("rauth")
            && message.contains("spectral density")
            && message.contains("finite"),
        "ordinary overflow refusal must identify the source and failed contract: {message}"
    );

    let periodic = engine
        .run_pnoise(&netlist, 1.0e6, &[1.0e3], "out", None, None, 0)
        .expect("PNoise binary scaling preserves the transferred result");
    assert_relative(
        periodic.output_noise[0],
        expected,
        0.1,
        "scaled overflowing-density PNoise result",
    );
}

#[test]
fn noisy_negative_branch_resistance_fails_closed_but_quiet_branch_is_allowed() {
    let noisy = parse_resistor("-0.6", "NOISY=1", true);
    let engine = Engine::new(SimulationConfig::default());
    let output = engine
        .build_circuit(&noisy)
        .expect("negative branch circuit builds")
        .get_node_by_name("out")
        .expect("output node exists");
    let error = engine
        .run_noise_ports_with_abort(&noisy, output, None, &[1.0e3], TEMPERATURE, &NoAbort)
        .expect_err("negative noisy resistance must fail closed");
    let message = error.to_string().to_ascii_lowercase();
    assert!(
        message.contains("rauth") && message.contains("finite and nonnegative"),
        "unexpected ordinary negative-resistance diagnostic: {message}"
    );
    let error = engine
        .run_pnoise(&noisy, 1.0e6, &[1.0e3], "out", None, None, 0)
        .expect_err("negative pnoise resistance must fail closed");
    let message = error.to_string().to_ascii_lowercase();
    assert!(
        message.contains("rauth") && message.contains("invalid noise resistance"),
        "unexpected pnoise negative-resistance diagnostic: {message}"
    );

    let quiet = parse_resistor("-0.6", "NOISY=0", true);
    assert_eq!(ordinary(&quiet, 1.0e3).output_noise_density, 0.0);
    assert_eq!(pnoise(&quiet, 1.0e3).output_noise[0], 0.0);
}

#[test]
fn active_branch_flicker_is_the_only_branch_noise_contract_pnoise_rejects() {
    let netlist = Netlist::parse(
        "active branch flicker\n\
         RAuth out 0 RM 0.6\n\
         .model RM R (KF=1e-12 AF=1 EF=1)\n\
         .options device zeroresistancetol=1\n\
         .end\n",
    )
    .expect("active branch flicker deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_pnoise(&netlist, 1.0e6, &[1.0e3], "out", None, None, 0)
        .expect_err("cyclostationary branch flicker must fail closed");
    let message = error.to_string();
    let normalized = message.to_ascii_lowercase();
    assert!(
        message.contains("cyclostationary colored-noise")
            && normalized.contains("branch-form resistor 'rauth'")
            && message.contains("cyclostationary flicker noise"),
        "unexpected branch flicker diagnostic: {message}"
    );
}

#[test]
fn a_promoted_switch_drives_a_current_observer_with_its_own_thermal_noise() {
    for on in [false, true] {
        let resistance = if on { 1e-3 } else { 1e10 };
        for (name, card) in [
            (
                "S2",
                format!(
                    "S2 in a ctl 0 sm\nVC ctl 0 {}\n.model sm SW(Ron=1m Roff=10G Vt=1)",
                    if on { 2 } else { 0 }
                ),
            ),
            (
                "W2",
                format!(
                    "W2 in a VS wm\nVS ctl 0 0\nIctl 0 ctl {}\n.model wm CSW(Ron=1m Roff=10G It=.5m)",
                    if on { "1m" } else { "0" }
                ),
            ),
        ] {
            let deck = Netlist::parse(&format!(
                "* switch branch noise\nV1 in 0 1 AC 1\n{card}\nRL a 0 1G NOISY=0\n\
                 Fmeter 0 out {name} 1\nRout out 0 1k NOISY=0\n.end"
            ))
            .unwrap();
            let gain = 1e3 / (1e9 + resistance);
            let ac = Engine::default()
                .run_ac(&deck, &[1e3])
                .unwrap()
                .pop()
                .unwrap();
            let n = ac
                .node_names
                .iter()
                .position(|s| s.eq_ignore_ascii_case("out"))
                .unwrap();
            assert_relative(ac.voltages[n].re, gain, 1e-6, "switch-controlled AC");
            let expected = 4. * K_BOLTZMANN * TEMPERATURE * resistance * gain * gain;
            let output = ordinary(&deck, 1e3);
            assert_relative(
                output.output_noise_density,
                expected,
                1e-6,
                "switch-controlled thermal PSD",
            );
        }
    }
}

#[test]
fn absolute_resistor_noise_temperature_is_dialect_specific() {
    use rspice_core::engine::SpiceDialect;
    for (dialect, temperature) in [
        (SpiceDialect::BestAvailable, TEMPERATURE),
        (SpiceDialect::Ngspice, TEMPERATURE + 27.),
        (SpiceDialect::Xyce, TEMPERATURE + 27.),
    ] {
        for branch in [false, true] {
            let net = parse_resistor("0.6", "TEMP=27 DTEMP=100", branch);
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
            let output = engine
                .build_circuit(&net)
                .unwrap()
                .get_node_by_name("out")
                .unwrap();
            let point = engine
                .run_noise_ports_with_abort(&net, output, None, &[1000.], TEMPERATURE, &NoAbort)
                .unwrap();
            assert_relative(
                point[0].output_noise_density,
                4. * K_BOLTZMANN * temperature * 0.6,
                2e-12,
                "absolute source temperature",
            );
        }
    }
}

#[test]
fn generated_resistors_inherit_resolved_passive_noise_controls() {
    for (flag, q, enabled) in [
        ("noiseless", 0, false),
        ("noiseless=1", 0, false),
        ("NOISE=0", 0, false),
        ("NOISY=0", 0, false),
        ("noisy={qflag}", 0, false),
        ("noisy={qflag}", 1, true),
    ] {
        let net = Netlist::parse(&format!(
            "helper noise\nR1 out 0 1k noiseless\nX1 out 0 cell qflag={q}\n\
             .subckt cell p n params: qflag=1\nC1 p n 1p Rpar=1k {flag}\n.ends\n\
             .tran 1n 32n NOISEFMAX=500meg NOISESEED=7\n.end\n"
        ))
        .unwrap();
        for f in [1., 1000.] {
            let point = ordinary(&net, f);
            let periodic = pnoise(&net, f);
            if enabled {
                let expected = 4. * K_BOLTZMANN * TEMPERATURE * 1e-3
                    / (4e-6 + (std::f64::consts::TAU * f * 1e-12).powi(2));
                assert_relative(point.output_noise_density, expected, 1e-8, "helper noise");
                assert_relative(
                    periodic.output_noise[0],
                    expected,
                    1e-8,
                    "periodic helper noise",
                );
            } else {
                assert!(point.contributions.is_empty());
                assert_eq!(point.output_noise_density, 0.);
                assert_eq!(periodic.output_noise[0], 0.);
            }
        }
        let transient = Engine::default().run_tran(&net, 32e-9, 1e-9).unwrap();
        let v = transient.try_voltage_waveform_named("out").unwrap();
        assert_eq!(v.iter().any(|x| x.abs() > 1e-15), enabled);
    }
}

#[test]
fn helper_noise_tracks_owner_model_precedence_and_sweeps() {
    use rspice_core::netlist::AnalysisCommand;
    let engine = Engine::default();
    for (instance, card, expected) in [
        ("NOISY=1", "noiseless={quiet}", [true, false, true]),
        ("NOISY=1", "NOISY={quiet}", [true, true, true]),
        ("", "NOISY={quiet}", [false, true, false]),
        ("NOISE={quiet}", "NOISY=0", [false, true, false]),
    ] {
        let net = Netlist::parse(&format!(
            "model and instance noise\n.param quiet=1\n\
             .model cm C({card})\nC1 out 0 1p cm Rpar=1k Rser=10 {instance}\n\
             .step param quiet list 0 1 0\n.end\n"
        ))
        .unwrap();
        let step = net
            .analyses
            .iter()
            .find_map(|cmd| match cmd {
                AnalysisCommand::Step(step) => Some(step),
                _ => None,
            })
            .unwrap();
        let runs = engine
            .step_netlists_for_command(&net, step, &[0., 1., 0.])
            .unwrap();
        assert_eq!(runs.len(), expected.len());
        for ((_, run), enabled) in runs.iter().zip(expected) {
            let circuit = engine.build_circuit(run).unwrap();
            assert_eq!(
                circuit.resistor_storage().noisy,
                [enabled; 2],
                "{instance} {card}"
            );
            assert_eq!(ordinary(run, 1000.).output_noise_density > 0., enabled);
        }
    }
}
