//! A physical trial temperature must precede expression and conditional replay.
use super::*;

#[test]
fn monte_carlo_trials_solve_at_the_same_temperature_as_their_expressions() {
    use crate::{SimulationConfig, SimulationConfigOverrides};
    let environment = MonteCarloEnvironment {
        temperature_celsius: 17.0,
        supply_voltage: Some(2.0),
        nominal_supply_voltage: Some(1.0),
        supply_source_names: vec!["VS".into()],
    };
    let mut reference = None;
    for workers in [1, 2] {
        for authored in ["", ".temp 40"] {
            let deck = Netlist::parse(&format!(
                "thermal trials\n{authored}\n.param p=1\n.tolerance p 0.1 uniform\n\
                 V1 out 0 {{TEMP*p}}\nV2 gain 0 {{p}}\nVS s 0 1\n\
                 I1 0 c 1m\nR3 c 0 1k TC=0.01\n.op\n.end"
            ))
            .unwrap();
            let mut config = SimulationConfig::default();
            config.resource_limits.max_parallel_workers = workers;
            let engine = Engine::try_new_for_netlist(
                config,
                &deck,
                SimulationConfigOverrides {
                    temperature_kelvin: Some(348.15),
                    ..Default::default()
                },
            )
            .unwrap();
            for variation_source in [
                MonteCarloVariationSource::ParameterTolerance,
                MonteCarloVariationSource::DeckStatistics,
            ] {
                for environment in [None, Some(&environment)] {
                    let trial = MonteCarloRunConfig {
                        first_trial: 0,
                        num_runs: 3,
                        seed: 31,
                        distribution: Distribution::Uniform { tolerance: 0.1 },
                        variation_source,
                        parameter_filter: None,
                        environment,
                    };
                    let values = engine
                        .run_monte_carlo_voltages_with_abort(&deck, &trial, &NoAbort)
                        .unwrap()
                        .variables;
                    let p = &values["V(GAIN)"].samples;
                    assert_eq!(p.len(), 3);
                    assert_ne!(p[0], p[1]);
                    assert_eq!(reference.get_or_insert_with(|| p.clone()), p);
                    let expected = environment.map_or(75.0, |env| env.temperature_celsius);
                    for (i, gain) in p.iter().enumerate() {
                        assert!((values["V(OUT)"].samples[i] / gain - expected).abs() < 1e-10);
                        assert!(
                            (values["V(C)"].samples[i] - (1.0 + (expected - 27.0) * 0.01)).abs()
                                < 1e-10
                        );
                        assert_eq!(
                            values["V(S)"].samples[i],
                            if environment.is_some() { 2.0 } else { 1.0 }
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_temperature_draw_overrides_the_host_for_tc_only_devices() {
    let engine = Engine::new_with_resolved_config(crate::SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    });
    let filter = ["TEMP".into()];
    for (cards, filter, nominal) in [
        ("", Some(&filter[..]), 75.0),
        (".tolerance TEMP 0.1 uniform", None, 75.0),
        (
            ".param TEMP=42\n.tolerance p 0.1 uniform",
            Some(&filter[..]),
            42.0,
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "temperature draw\n.temp 40\n.param p=1\n{cards}\nI1 0 c 1m\nR1 c 0 1k TC=.01\n.end"
        ))
        .unwrap();
        let result = engine
            .run_monte_carlo_with_options(
                &deck,
                3,
                31,
                Distribution::Uniform { tolerance: 0.1 },
                filter,
            )
            .unwrap();
        let samples = &result.variables["V(C)"].samples;
        assert_eq!(samples.len(), 3);
        assert_ne!(samples[0], samples[1]);
        for voltage in samples {
            let temp = 27.0 + (voltage - 1.0) * 100.0;
            assert!((0.9..=1.1).contains(&(temp / nominal)), "{temp}");
        }
    }
}

#[test]
fn a_temperature_tolerance_cannot_displace_a_fixed_trial_environment() {
    let deck = Netlist::parse(
        "fixed environment\n.temp 40\n.tolerance TEMP 0.1 uniform\nV1 out 0 {TEMP}\n.end",
    )
    .unwrap();
    let mut study = MonteCarloStudyConfig::new(1, 1, vec!["temperature".into()]);
    study.environment = Some(MonteCarloEnvironment {
        temperature_celsius: 17.0,
        supply_voltage: None,
        nominal_supply_voltage: None,
        supply_source_names: vec![],
    });
    for source in [
        MonteCarloVariationSource::ParameterTolerance,
        MonteCarloVariationSource::DeckStatistics,
    ] {
        study.variation_source = source;
        let error = Engine::default()
            .run_monte_carlo_measurements_with_abort(
                &deck,
                &study,
                &NoAbort,
                |_, _, _, _| unreachable!(),
            )
            .unwrap_err();
        assert!(error.to_string().contains(".TOLERANCE TEMP"), "{error}");
    }
}

#[test]
fn automatic_temperature_bindings_do_not_draw_random_samples() {
    let engine = Engine::default();
    let deck = Netlist::parse(
        "fixed run temperature\n.options temp=85 tnom=27\n.param gain=1\n\
         Va a 0 {temp}\nVb b 0 {temper}\nVt t 0 {vt}\nVn n 0 {tnom}\n\
         Vx x 0 {gain}\nI1 0 c 1m\nR1 c 0 1k TC=.01\n.op\n.end",
    )
    .unwrap();
    let run = |filter: Option<&[String]>| {
        engine
            .run_monte_carlo_with_options(
                &deck,
                4,
                37,
                Distribution::Uniform { tolerance: 0.1 },
                filter,
            )
            .unwrap()
            .variables
    };
    let all = run(None);
    let only_gain = run(Some(&["gain".into()]));
    assert_eq!(all["V(X)"].samples, only_gain["V(X)"].samples);
    assert!(all["V(X)"].samples.windows(2).any(|w| w[0] != w[1]));
    for (name, reference) in [
        ("V(A)", 85.),
        ("V(B)", 85.),
        ("V(T)", crate::constants::thermal_voltage(358.15)),
        ("V(N)", 27.),
        ("V(C)", 1.58),
    ] {
        assert_eq!(all[name].samples.len(), 4);
        for sample in &all[name].samples {
            assert!((sample - reference).abs() < 1e-10, "{name} = {sample}");
        }
    }

    let varied = run(Some(&["TEMP".into()]));
    let temps = &varied["V(A)"].samples;
    assert!(temps.windows(2).any(|w| w[0] != w[1]));
    for (i, &celsius) in temps.iter().enumerate() {
        assert_eq!(varied["V(B)"].samples[i], celsius);
        let vt = crate::constants::thermal_voltage(celsius + 273.15);
        assert!((varied["V(T)"].samples[i] - vt).abs() < 1e-12);
        assert!((varied["V(C)"].samples[i] - (1. + (celsius - 27.) * 0.01)).abs() < 1e-10);
    }
}

#[test]
fn monte_carlo_temperature_precedes_replay_and_preserves_trial_state() {
    let engine = Engine::default();
    for variation in [
        MonteCarloVariationSource::ParameterTolerance,
        MonteCarloVariationSource::DeckStatistics,
    ] {
        let r = if variation == MonteCarloVariationSource::DeckStatistics {
            "{aunif(1000,200)}"
        } else {
            "1000"
        };
        let source = format!(
            "MC thermal replay\n.param R={r} OFFSET=10\nV1 in 0 DC 1\nRS in out {{R*(1+TEMP/100)+OFFSET}}\n.if (TEMP>30)\nRHOT out 0 2k\n.else\nRCOLD out 0 1k\n.endif\nVKEEP keep 0 1\nRKEEP keep 0 1k\n.options TEMP=12 GMIN=0\n.end\n"
        );
        let mut nominal = Netlist::parse(&source).unwrap();
        nominal.retain_overlay_parameters([("OFFSET".into(), 15.0)].into());
        nominal.retain_device_parameter(("RKEEP".into(), "R".into()), 1234.0);
        nominal.spectre_statistical_coordinate =
            Some(crate::netlist::SpectreStatisticalCoordinate {
                axes: vec![("outer".into(), 7.0)],
                ..Default::default()
            });
        let replay = engine
            .step_temperature_netlist(&nominal, 37.0, &NoAbort)
            .unwrap()
            .0;
        let coordinate = replay.spectre_statistical_coordinate.as_ref().unwrap();
        assert_eq!(coordinate.axes, [("outer".into(), 7.0)]);
        assert_eq!(coordinate.temperature_celsius, 37.0);
        let mut draws = Vec::new();
        for temperature in [17.0, 37.0] {
            let mut study = MonteCarloStudyConfig::new(3, 31, vec!["draw".into()]);
            study.first_trial = 2;
            study.distribution = Distribution::Uniform { tolerance: 0.2 };
            study.variation_source = variation;
            if variation == MonteCarloVariationSource::ParameterTolerance {
                study.parameter_filter = vec!["R".into()];
            }
            study.environment = Some(MonteCarloEnvironment {
                temperature_celsius: temperature,
                supply_voltage: Some(2.0),
                nominal_supply_voltage: Some(1.0),
                supply_source_names: vec!["V1".into()],
            });
            let result = engine
                .run_monte_carlo_measurements_with_abort(
                    &nominal,
                    &study,
                    &NoAbort,
                    |engine, trial, _, abort| {
                        assert_eq!(trial.params.get("TEMP"), Some(temperature));
                        assert_eq!(trial.params.get("TEMPER"), Some(temperature));
                        assert!(
                            (trial.params.get("VT").unwrap()
                                - crate::constants::thermal_voltage(temperature + 273.15))
                            .abs()
                                < 1e-15
                        );
                        assert_eq!(trial.params.get("OFFSET"), Some(15.0));
                        assert_eq!(
                            trial
                                .elements
                                .iter()
                                .any(|element| element.name.eq_ignore_ascii_case("RHOT")),
                            temperature > 30.0
                        );
                        let r = trial.params.get("R").unwrap();
                        let point = engine.run_dc_op_with_abort(trial, abort)?;
                        let index = point
                            .node_names
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case("out"))
                            .unwrap();
                        let load = if temperature > 30.0 { 2000.0 } else { 1000.0 };
                        let expected = 2.0 * load / (load + r * (1.0 + temperature / 100.0) + 15.0);
                        assert!((point.node_voltages[index] - expected).abs() < 1e-9);
                        let branch = point
                            .branch_names
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case("VKEEP"))
                            .unwrap();
                        assert!((point.branch_currents[branch] + 1.0 / 1234.0).abs() < 1e-12);
                        Ok(vec![r])
                    },
                )
                .unwrap();
            assert_eq!(result.num_failures, 0);
            assert_eq!(
                result.successful_trial_indices.as_deref(),
                Some(&[2, 3, 4][..])
            );
            draws.push(result.variables["draw"].samples.clone());
        }
        assert_eq!(
            draws[0], draws[1],
            "temperature must not redraw the original random coordinate"
        );
        assert!(draws[0].windows(2).any(|pair| pair[0] != pair[1]));
    }
    let nominal =
        Netlist::parse("fixed environment\n.param R=1000\nV1 out 0 1\nR1 out 0 {R}\n.end\n")
            .unwrap();
    let mut study = MonteCarloStudyConfig::new(2, 1, vec!["temperature".into()]);
    study.environment = Some(MonteCarloEnvironment {
        temperature_celsius: 37.0,
        supply_voltage: None,
        nominal_supply_voltage: None,
        supply_source_names: vec![],
    });
    let result = engine
        .run_monte_carlo_measurements_with_abort(&nominal, &study, &NoAbort, |_, trial, _, _| {
            Ok(vec![trial.params.get("TEMP").unwrap()])
        })
        .unwrap();
    assert_eq!(result.variables["temperature"].samples, [37.0, 37.0]);
    study.parameter_filter = vec!["TEMP".into()];
    assert!(
        engine
            .run_monte_carlo_measurements_with_abort(&nominal, &study, &NoAbort, |_, _, _, _| Ok(
                vec![0.0]
            ))
            .is_err()
    );
    assert!(matches!(
        engine.step_temperature_netlist(&nominal, 37.0, &crate::abort_signal::ImmediateAbort),
        Err(SimulationError::Aborted)
    ));
    assert!(
        engine
            .step_temperature_netlist(&nominal, -273.15, &NoAbort)
            .is_err()
    );
}
