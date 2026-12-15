//! A `.TOLERANCE` parameter varies by its own stated spread in a Monte Carlo
//! and reads nominal everywhere else.
use super::*;

/// A first-order low-pass with a 1 kHz corner, both parts at ±5 %.
fn low_pass(distribution: &str) -> Netlist {
    Netlist::parse(&format!(
        "RC low-pass\n.param rr=1k cc=159.15494309189535n\nV1 in 0 DC 0 AC 1\n\
         R1 in out {{rr}}\nC1 out 0 {{cc}}\n.TOLERANCE rr 0.05 {distribution}\n\
         .TOLERANCE cc 0.05 {distribution}\n.end\n"
    ))
    .unwrap()
}

/// The corner frequency from one AC point: |H(f0)|² = 1 / (1 + (f0/fc)²).
fn corner(engine: &Engine, circuit: &Netlist) -> Result<Vec<Value>, SimulationError> {
    let f0 = 1.0e3;
    let point = &engine.run_ac(circuit, &[f0])?[0];
    let out = point
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    let gain = point.voltages[out].norm_sqr();
    Ok(vec![f0 / (1.0 / gain - 1.0).sqrt()])
}

fn corners(circuit: &Netlist, study: &MonteCarloStudyConfig) -> Vec<Value> {
    Engine::default()
        .run_monte_carlo_measurements_with_abort(circuit, study, &NoAbort, |engine, trial, _, _| {
            corner(engine, trial)
        })
        .unwrap()
        .variables["fc"]
        .samples
        .clone()
}

#[test]
fn physical_tolerance_recording_keeps_the_exact_seeded_circuit_draws() {
    use crate::statistical_draws::part_tolerance_parameter;
    let flat = part_tolerance_parameter("Rfeed", 10);
    let nested = part_tolerance_parameter("XA/Xcell/C1", 11);
    let deck = |physical, trial: &str| {
        let owner = if physical {
            format!(" RSPICE_PART={flat}")
        } else {
            String::new()
        };
        let scale = if physical { " RSPICE_SCALE=1e-7" } else { "" };
        Netlist::parse(&format!(
            "physical draws\n.param __rspice_tol_10=1k {nested}=1\n\
             .TOLERANCE __rspice_tol_10 0.05 GAUSS SIGMA=3{owner}\n\
             .TOLERANCE {nested} 0.1 UNIFORM{scale}\n\
             V1 in 0 AC 1\nRfeed in out {{__rspice_tol_10}}\n\
             .subckt leaf o params: scale=1\nC1 o 0 {{100n*scale}}\n.ends leaf\n\
             .subckt stage o params: cap=1\nXcell o leaf scale={{cap}}\n.ends stage\n\
             XA out stage cap={{{nested}}}\n{trial}\n.end\n"
        ))
        .unwrap()
    };
    let engine = Engine::default();
    let run = |physical| {
        let recorder = DrawRecorder::new();
        let _guard = recorder.install();
        let circuit = deck(physical, ".RSPICE_SPECTRE_STAT S1~T,12345,2,R,PM");
        let result = corner(&engine, &circuit).unwrap();
        (result, recorder.take())
    };
    let (original, before) = run(false);
    let (actual, after) = run(true);
    assert_eq!(original, actual);
    assert_eq!(after.draws.len(), 2);
    for (raw, draw) in before.draws.iter().zip(&after.draws) {
        let (name, factor) = if raw.quantity.parameter == "multiplier" {
            ("XA/Xcell/C1", 1e-7)
        } else {
            ("Rfeed", 1.0)
        };
        assert_eq!(draw.quantity.owner, DrawOwner::Instance(name.to_owned()));
        assert_eq!(draw.quantity.parameter, "value");
        assert_eq!(draw.quantity.nominal, raw.quantity.nominal * factor);
        assert_eq!(
            draw.quantity.spread.value(),
            raw.quantity.spread.value() * factor
        );
        assert_eq!(draw.value, raw.value * factor);
    }
    let batch = |physical| {
        engine
            .run_monte_carlo_measurements_with_abort(
                &deck(physical, ""),
                &MonteCarloStudyConfig::new(12, 91, vec!["fc".to_owned()]),
                &NoAbort,
                |engine, trial, _, _| corner(engine, trial),
            )
            .unwrap()
    };
    let before = batch(false);
    let after = batch(true);
    assert_eq!(
        before.variables["fc"].samples,
        after.variables["fc"].samples
    );
    let (before, after) = (before.draws.unwrap(), after.draws.unwrap());
    assert_eq!(
        after.quantities[0].owner,
        DrawOwner::Instance("Rfeed".to_owned())
    );
    assert_eq!(
        after.quantities[1].owner,
        DrawOwner::Instance("XA/Xcell/C1".to_owned())
    );
    assert_eq!(before.columns[0], after.columns[0]);
    for (scale, value) in before.columns[1].iter().zip(&after.columns[1]) {
        assert_eq!(scale * 1e-7, *value);
    }
}

#[test]
fn nested_rc_trials_replay_across_workers_and_match_flat_by_draw() {
    use crate::statistical_draws::part_tolerance_parameter;
    let a = part_tolerance_parameter("XA/Xrc/R1", 1);
    let b = part_tolerance_parameter("XB/Xrc/R1", 1);
    let header = format!(
        "two filters\n.param {a}=1 {b}=1\n.TOLERANCE {a} 0.05 GAUSS\n.TOLERANCE {b} 0.1 UNIFORM\nV1 in 0 AC 1\n"
    );
    let nested = format!(
        "{header}\
        .subckt rc i o params: scale=1 rnom=1k\n\
        R1 i o {{rnom*scale}}\nC1 o 0 100n\n.ends rc\n\
        .subckt stage i o params: gain=1 rr=1k\n\
        Xrc i o rc scale={{gain}} rnom={{rr}}\n.ends stage\n\
        XA in left stage gain={{{a}}}\nXB in right stage gain={{{b}}} rr=2k\n.end\n"
    );
    let flat = format!(
        "{header}\
        RA in left {{1k*{a}}}\nCA left 0 100n\n\
        RB in right {{2k*{b}}}\nCB right 0 100n\n.end\n"
    );
    let simulate = |deck: &str, workers: usize, first| {
        let mut config = Engine::default().config().clone();
        config.resource_limits.max_parallel_workers = workers;
        let circuit = Netlist::parse(deck).unwrap();
        let mut study =
            MonteCarloStudyConfig::new(24 - first, 91, vec!["left".into(), "right".into()]);
        study.first_trial = first;
        Engine::new(config)
            .run_monte_carlo_measurements_with_abort(
                &circuit,
                &study,
                &NoAbort,
                |engine, trial, _, _| {
                    let ac = engine.run_ac(trial, &[1e3])?;
                    Ok(["left", "right"]
                        .iter()
                        .map(|name| {
                            let i = ac[0]
                                .node_names
                                .iter()
                                .position(|n| n.eq_ignore_ascii_case(name))
                                .unwrap();
                            ac[0].voltages[i].norm()
                        })
                        .collect())
                },
            )
            .unwrap()
    };
    let all = simulate(&nested, 1, 0);
    let abort = Engine::default().run_monte_carlo_measurements_with_abort(
        &Netlist::parse(&nested).unwrap(),
        &MonteCarloStudyConfig::new(24, 91, vec!["left".into()]),
        &crate::abort_signal::ImmediateAbort,
        |_, _, _, _| panic!("cancelled trials must not solve"),
    );
    assert!(matches!(abort, Err(SimulationError::Aborted)));
    let draws = all.draws.as_ref().unwrap();
    assert_eq!(draws.quantities.len(), 2);
    assert_eq!(
        draws.quantities[0].owner,
        DrawOwner::Instance("XA/Xrc/R1".into())
    );
    assert_eq!(
        draws.quantities[1].owner,
        DrawOwner::Instance("XB/Xrc/R1".into())
    );
    assert_ne!(draws.columns[0], draws.columns[1]);
    assert!(
        draws.columns[1]
            .iter()
            .all(|value| (0.9..=1.1).contains(value))
    );
    for (source, first) in [(&nested, 7), (&flat, 0)] {
        let compared = simulate(source, 4, first);
        for (column, node) in ["left", "right"].iter().enumerate() {
            let values = &compared.variables[*node].samples;
            let scales = &draws.columns[column][first..];
            assert_eq!(compared.draws.as_ref().unwrap().columns[column], scales);
            for ((value, expected), scale) in values
                .iter()
                .zip(&all.variables[*node].samples[first..])
                .zip(scales)
            {
                let omega_rc = std::f64::consts::TAU * 1e3 * [1e3, 2e3][column] * scale * 100e-9;
                assert!((value - expected).abs() < 1e-9);
                assert!(
                    (value - 1.0 / omega_rc.hypot(1.0)).abs() < 1e-9,
                    "{node} sample {value}, multiplier {scale}"
                );
            }
        }
    }
}

#[test]
fn gaussian_part_tolerances_give_the_corner_frequency_its_expected_spread() {
    let circuit = low_pass("GAUSS");
    let nominal = corner(&Engine::default(), &circuit).unwrap()[0];
    assert!((nominal - 1.0e3).abs() < 1e-6, "nominal corner {nominal}");
    // ±5 % at 3σ on R and C: ln fc = -ln R - ln C + k, so the corner's
    // relative σ is √2 · 0.05/3 = 2.357 %. N = 1000 puts the sample σ's
    // standard error at 1/√(2(N-1)) = 2.24 %; the bound is four of them.
    let expected = std::f64::consts::SQRT_2 * 0.05 / 3.0;
    for source in [
        MonteCarloVariationSource::ParameterTolerance,
        MonteCarloVariationSource::DeckStatistics,
    ] {
        let mut study = MonteCarloStudyConfig::new(1000, 7, vec!["fc".into()]);
        study.variation_source = source;
        let samples = corners(&circuit, &study);
        let n = samples.len() as f64;
        let mean = samples.iter().sum::<f64>() / n;
        let sigma = (samples.iter().map(|f| (f - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt();
        let relative = sigma / mean;
        assert!(
            (relative / expected - 1.0).abs() < 4.0 / (2.0 * (n - 1.0)).sqrt(),
            "{source:?}: corner σ {relative} against {expected}"
        );
        assert!(
            (mean - 1.0e3).abs() < 4.0 * expected * 1.0e3 / n.sqrt(),
            "{source:?}: mean corner {mean}"
        );
    }
}

#[test]
fn a_worst_case_study_puts_every_part_at_an_end_of_its_band() {
    let circuit = low_pass("UNIFORM");
    let mut study = MonteCarloStudyConfig::new(64, 3, vec!["fc".into()]);
    study.distribution = Distribution::WorstCase { tolerance: 0.01 };
    let ends = [(1.05, 1.05), (1.05, 0.95), (0.95, 0.95)].map(|(r, c)| 1.0e3 / (r * c));
    let samples = corners(&circuit, &study);
    for fc in &samples {
        assert!(
            ends.iter().any(|end| (fc / end - 1.0).abs() < 1e-9),
            "corner {fc} is not at a band end"
        );
    }
    for end in ends {
        assert!(samples.iter().any(|fc| (fc / end - 1.0).abs() < 1e-9));
    }
}

#[test]
fn uniform_part_tolerances_stay_inside_their_band() {
    let circuit = low_pass("UNIFORM");
    let mut study = MonteCarloStudyConfig::new(200, 11, vec!["fc".into()]);
    study.distribution = Distribution::Gaussian { sigma: 0.5 };
    let samples = corners(&circuit, &study);
    let (low, high) = (1.0e3 / (1.05 * 1.05), 1.0e3 / (0.95 * 0.95));
    assert!(samples.iter().all(|fc| (low..=high).contains(fc)));
    assert!(samples.windows(2).any(|pair| pair[0] != pair[1]));
}

#[test]
fn a_tolerance_on_an_undefined_parameter_is_refused() {
    let circuit =
        Netlist::parse("undefined\nV1 in 0 1\nR1 in 0 1k\n.TOLERANCE nothing 0.05 GAUSS\n.end\n")
            .unwrap();
    let study = MonteCarloStudyConfig::new(2, 1, vec!["x".into()]);
    let error = Engine::default()
        .run_monte_carlo_measurements_with_abort(&circuit, &study, &NoAbort, |_, _, _, _| {
            Ok(vec![0.0])
        })
        .unwrap_err();
    assert!(error.to_string().contains("NOTHING"), "{error}");
    assert!(Netlist::parse("negative\n.param p=1\n.TOLERANCE p -0.05\n.end\n").is_err());
}
