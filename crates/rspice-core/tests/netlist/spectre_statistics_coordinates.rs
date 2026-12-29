//! A Spectre `statistics` block is executed from the run coordinate.
//!
//! Monte Carlo stamps its own statistical coordinate per trial. Every other
//! coordinate — plain, `.STEP`, `.TEMP`, or DATA — gets one from the canonical
//! deck-plan materializer, so a swept statistical deck draws a distinct sample
//! per point and replays bit-for-bit from the same plan.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::execution::DeckPlan;
use rspice_core::netlist::Netlist;

struct TempDeckDir(PathBuf);

impl TempDeckDir {
    fn new(test_name: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock is after UNIX epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rspice_spectre_statistics_coordinates_{}_{}_{}",
            test_name,
            std::process::id(),
            nonce
        ));
        fs::create_dir_all(&dir).expect("create temp deck dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDeckDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const STATISTICS_LIBRARY: &str = "simulator lang=spectre\n\
                                  statistics {\n\
                                  process {\n\
                                  vary rtop dist=gauss std=100\n\
                                  }\n\
                                  }\n";

/// A resistive divider whose top resistor is the varied process parameter.
/// Neither resistor declares a temperature coefficient, so `V(out)` moves
/// only when the statistical draw moves.
fn swept_statistical_deck(directory: &Path, sweep: &str) -> Netlist {
    let library = directory.join("process.scs");
    fs::write(&library, STATISTICS_LIBRARY).expect("write Spectre statistics library");
    let deck = directory.join("divider.cir");
    fs::write(
        &deck,
        format!(
            "Spectre statistics under an authored sweep\n\
             .param rtop=1k\n\
             .include \"{}\"\n\
             V1 in 0 1\n\
             R1 in out {{rtop}}\n\
             R2 out 0 1k\n\
             {sweep}\n\
             .op\n\
             .end\n",
            library.display().to_string().replace('\\', "/")
        ),
    )
    .expect("write statistical deck");
    Netlist::parse_file(&deck).expect("statistical deck parses")
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

/// `V(out)` at every planned coordinate, as raw bits so replay equality is
/// exact rather than approximate.
fn swept_output_bits(netlist: &Netlist) -> Vec<u64> {
    let engine = engine();
    let plan = DeckPlan::from_netlist(netlist, &engine.config().resource_limits)
        .expect("deck plan is canonical");
    let materializer = engine
        .prepare_deck_plan_materializer_with_abort(netlist, &plan, &NoAbort)
        .expect("deck plan materializes");
    assert!(
        materializer.len() >= 2,
        "the sweep must plan at least two coordinates, got {}",
        materializer.len()
    );
    (0..materializer.len())
        .map(|index| {
            let run = materializer
                .materialize_run(index)
                .expect("coordinate materializes");
            let result = engine
                .run_dc_op(run.netlist())
                .expect("statistical operating point converges");
            result
                .try_voltage_named("out")
                .expect("V(out) is reported")
                .to_bits()
        })
        .collect()
}

#[test]
fn a_statistical_coordinate_uses_the_host_temperature_unless_the_plan_moves_it() {
    let directory = TempDeckDir::new("temperature_override");
    let engine = Engine::new_with_resolved_config(SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    });
    for (card, expected) in [
        (".options temp=40", &[75.0][..]),
        (".temp 17 25", &[17.0, 25.0]),
        (".step temp list 17 25", &[17.0, 25.0]),
    ] {
        let deck = swept_statistical_deck(directory.path(), card);
        let plan = DeckPlan::from_netlist(&deck, &engine.config().resource_limits).unwrap();
        let materializer = engine
            .prepare_deck_plan_materializer_with_abort(&deck, &plan, &NoAbort)
            .unwrap();
        assert_eq!(materializer.len(), expected.len());
        for (index, &celsius) in expected.iter().enumerate() {
            let row = materializer
                .materialize_coordinate_with_abort(index, &NoAbort)
                .unwrap();
            let coordinate = row
                .netlist()
                .spectre_statistical_coordinate
                .as_ref()
                .unwrap();
            assert_eq!(coordinate.temperature_celsius, celsius);
        }
    }
}

#[test]
fn temperature_sweep_draws_one_sample_per_coordinate_and_replays_exactly() {
    let directory = TempDeckDir::new("temp_sweep");
    let netlist = swept_statistical_deck(directory.path(), ".TEMP 20 40 60");
    assert!(
        !netlist.spectre_statistics.variations.is_empty(),
        "the included Spectre library must contribute a statistical plan"
    );

    let first = swept_output_bits(&netlist);
    let replay = swept_output_bits(&netlist);
    assert_eq!(
        first, replay,
        "the same plan and seed must replay bit-for-bit"
    );

    assert_eq!(first.len(), 3);
    assert_ne!(
        first[0], first[1],
        "two temperature coordinates must draw different samples"
    );
    assert_ne!(
        first[1], first[2],
        "two temperature coordinates must draw different samples"
    );

    // The nominal divider is exactly 0.5; a coordinate that never sampled
    // would land there.
    for (index, bits) in first.iter().enumerate() {
        let voltage = f64::from_bits(*bits);
        assert!(
            (voltage - 0.5).abs() > 1e-6,
            "coordinate {index} ran nominal instead of sampling: V(out)={voltage}"
        );
        assert!(
            voltage.is_finite() && voltage > 0.0 && voltage < 1.0,
            "coordinate {index} produced an implausible divider output {voltage}"
        );
    }
}

#[test]
fn parameter_step_draws_one_sample_per_coordinate_and_replays_exactly() {
    let directory = TempDeckDir::new("param_step");
    let netlist = swept_statistical_deck(directory.path(), ".STEP PARAM rtop 1k 3k 1k");

    let first = swept_output_bits(&netlist);
    let replay = swept_output_bits(&netlist);
    assert_eq!(
        first, replay,
        "the same plan and seed must replay bit-for-bit"
    );
    assert_eq!(first.len(), 3);
    assert_ne!(first[0], first[1]);
    assert_ne!(first[1], first[2]);

    // Each coordinate re-centres the distribution on its own swept nominal,
    // so the outputs must fall in the swept order even after perturbation:
    // a 100-ohm standard deviation cannot cross a 1k step.
    let voltages = first
        .iter()
        .map(|bits| f64::from_bits(*bits))
        .collect::<Vec<_>>();
    assert!(
        voltages[0] > voltages[1] && voltages[1] > voltages[2],
        "sampled dividers must stay ordered by their swept nominal: {voltages:?}"
    );
}

#[test]
fn a_plan_attached_after_parsing_reaches_folded_values_and_keeps_typed_edits() {
    use rspice_core::netlist::{ElementKind, SpectreStatisticalCoordinate};
    let directory = TempDeckDir::new("attached");
    let plan = swept_statistical_deck(directory.path(), "").spectre_statistics;
    let coordinate = SpectreStatisticalCoordinate {
        seed: 17,
        ..Default::default()
    };
    let sample = |deck: &Netlist| {
        engine()
            .run_dc_op(deck)
            .unwrap()
            .try_voltage_named("out")
            .unwrap()
    };
    for value in ["{rtop}", "{alias}", "1k"] {
        let source = format!(
            "late plan\n.param rtop=1k alias={{rtop}}\nV1 in 0 1\nR1 in out {value}\nR2 out 0 1k\n.end"
        );
        let mut deck = Netlist::parse(&source).unwrap();
        deck.spectre_statistics = plan.clone();
        assert_eq!(sample(&deck), 0.5);
        let ElementKind::Resistor { value: load, .. } = &mut deck.elements[2].kind else {
            unreachable!()
        };
        *load = 2000.;
        deck.spectre_statistical_coordinate = Some(coordinate.clone());
        let draw = plan.sample_process(&deck.params, &coordinate).unwrap()["RTOP"];
        assert!((draw - 1000.).abs() > 1.);
        let top = if value == "1k" { 1000. } else { draw };
        let actual = sample(&deck);
        assert!(
            (actual - 2000. / (2000. + top)).abs() < 1e-12,
            "{value} {actual}"
        );
        assert_eq!(actual, sample(&deck));
    }
}

#[test]
fn an_attached_plan_reuses_the_parsed_include_and_respects_replay_limits() {
    let directory = TempDeckDir::new("attached_include");
    let plan = swept_statistical_deck(directory.path(), "").spectre_statistics;
    let include = directory.path().join("cell.inc");
    fs::write(&include, "R1 in out {rtop}\n").unwrap();
    let source = "late include\n.param rtop=1k\nV1 in 0 1\n.include cell.inc\nR2 out 0 1k\n.end";
    let deck = Netlist::parse_with_path(source, &directory.path().join("root.cir")).unwrap();
    fs::remove_file(include).unwrap();
    let (mut deck, _) = Engine::create_perturbed_netlist_multi_with_limits_and_abort(
        &deck,
        &[("rtop".into(), 2e3), ("R2:R".into(), 4e3)],
        Default::default(),
        &NoAbort,
    )
    .unwrap();
    let coordinate = rspice_core::netlist::SpectreStatisticalCoordinate {
        seed: 17,
        ..Default::default()
    };
    let draw = plan.sample_process(&deck.params, &coordinate).unwrap()["RTOP"];
    deck.spectre_statistics = plan;
    deck.spectre_statistical_coordinate = Some(coordinate);
    let actual = engine()
        .run_dc_op(&deck)
        .unwrap()
        .try_voltage_named("out")
        .unwrap();
    assert!((actual - 4000. / (4000. + draw)).abs() < 1e-12, "{actual}");
    let mut limited = SimulationConfig::default();
    limited.resource_limits.max_netlist_bytes = source.len() - 1;
    assert!(matches!(
        Engine::new(limited).run_dc_op(&deck),
        Err(rspice_core::SimulationError::ResourceLimit(_))
    ));
}

#[test]
fn cached_replay_charges_each_expansion_and_each_distinct_file() {
    for payload in [
        "* short\n",
        "* repeated include dominates the expanded size\n",
    ] {
        check_cached_source_limits(payload);
    }
}

fn check_cached_source_limits(payload: &str) {
    use rspice_core::netlist::{NetlistParseOptions, SpectreStatisticalCoordinate};
    use rspice_core::{ResourceKind, ResourceLimits, SimulationError};
    let directory = TempDeckDir::new("cached_limits");
    let plan = swept_statistical_deck(directory.path(), "").spectre_statistics;
    let include = directory.path().join("cell.inc");
    fs::write(&include, payload).unwrap();
    let inline = "bounded\n.param rtop=1k\n.if temp > 50\nV1 in 0 2\n.else\nV1 in 0 1\n.endif\n\
                  R1 in out {rtop}\nR2 out 0 1k\n.end\n";
    let source = inline.replace(".if", ".include cell.inc\n.include ./cell.inc\n.if");
    let bytes = payload.len();
    let expanded = source.len().max(inline.len() + 2 * bytes);
    let limits = |files, rendering| {
        ResourceLimits::default().with(|limits| {
            limits.max_dependency_source_bytes = files;
            limits.max_expanded_source_bytes = rendering;
        })
    };
    let exact = limits(bytes, expanded);
    let cached = Netlist::parse_with_path_and_options(
        &source,
        &directory.path().join("root.cir"),
        NetlistParseOptions {
            resource_limits: exact,
            ..Default::default()
        },
    )
    .unwrap();
    fs::remove_file(include).unwrap();
    for attached in [false, true] {
        let solve = |mut deck: Netlist, resource_limits| {
            if attached {
                deck.spectre_statistics = plan.clone();
                deck.spectre_statistical_coordinate = Some(SpectreStatisticalCoordinate {
                    temperature_celsius: 27.,
                    seed: 17,
                    ..Default::default()
                });
            }
            Engine::new(SimulationConfig {
                temperature: if attached { 300.15 } else { 348.15 },
                resource_limits,
                ..Default::default()
            })
            .run_dc_op(&deck)
            .map(|op| op.try_voltage_named("out").unwrap())
        };
        let expected = solve(Netlist::parse(inline).unwrap(), limits(1, 1)).unwrap();
        assert_eq!(solve(cached.clone(), exact).unwrap(), expected);
        assert_eq!(
            solve(cached.clone(), ResourceLimits::default()).unwrap(),
            expected
        );
        for (limits, kind, requested) in [
            (
                limits(bytes - 1, expanded),
                ResourceKind::DependencySourceBytes,
                bytes,
            ),
            (
                limits(bytes, expanded - 1),
                ResourceKind::ExpandedSourceBytes,
                expanded,
            ),
        ] {
            assert!(
                matches!(solve(cached.clone(), limits), Err(SimulationError::ResourceLimit(error))
                if error.resource == kind && error.requested == requested && error.limit == requested - 1)
            );
        }
    }
}

#[test]
fn changing_a_bound_plan_moves_only_the_current_process_variables() {
    use rspice_core::analysis::monte_carlo::Distribution;
    use rspice_core::engine::{MonteCarloRunConfig, MonteCarloVariationSource};
    use rspice_core::netlist::{SpectreSpread, SpectreStatisticalCoordinate};
    let directory = TempDeckDir::new("changed");
    let original = swept_statistical_deck(directory.path(), "").spectre_statistics;
    let deck = |directive: &str| {
        Netlist::parse(&format!(
        "retarget\n.param rtop=1k rb=2k\n{directive}\nV1 in 0 1\nR1 in out {{rtop}}\nR2 out 0 {{rb}}\n.end"
    )).unwrap()
    };
    let authored = deck(&original.to_parser_directive().unwrap());
    let mut attached = deck("");
    attached.spectre_statistics = original;
    let (replayed, _) = Engine::create_perturbed_netlist_multi_with_limits_and_abort(
        &attached,
        &[],
        Default::default(),
        &NoAbort,
    )
    .unwrap();
    let coordinate = SpectreStatisticalCoordinate {
        temperature_celsius: 27.,
        seed: 17,
        ..Default::default()
    };
    for mut active in [authored, replayed] {
        active.spectre_statistical_coordinate = Some(coordinate.clone());
        let check = |active: &Netlist| {
            let sampled = active
                .spectre_statistics
                .sample_process(&active.params, &coordinate)
                .unwrap();
            let top = sampled.get("RTOP").copied().unwrap_or(1e3);
            let load = sampled.get("RB").copied().unwrap_or(2e3);
            let expected = load / (top + load);
            let op = engine().run_dc_op(active).unwrap();
            assert!((op.try_voltage_named("out").unwrap() - expected).abs() < 1e-12);
            for variation_source in [
                MonteCarloVariationSource::ParameterTolerance,
                MonteCarloVariationSource::DeckStatistics,
            ] {
                let study = MonteCarloRunConfig {
                    first_trial: 0,
                    num_runs: 2,
                    seed: 17,
                    distribution: Distribution::Uniform { tolerance: 0.1 },
                    variation_source,
                    parameter_filter: None,
                    environment: None,
                };
                let data = engine()
                    .run_monte_carlo_voltages_with_abort(active, &study, &NoAbort)
                    .unwrap();
                assert!(
                    (data.variables["V(OUT)"].samples[0] - expected).abs() < 1e-12,
                    "{variation_source:?}"
                );
            }
        };
        active.spectre_statistics.variations[0].spread =
            SpectreSpread::StandardDeviation("150".into());
        check(&active);
        active.spectre_statistics.variations[0].parameter = "rb".into();
        check(&active);
    }
}

#[test]
fn removing_a_plan_recovers_the_nominal_source() {
    let directory = TempDeckDir::new("removed");
    let plan = swept_statistical_deck(directory.path(), "").spectre_statistics;
    let mut deck = Netlist::parse(&format!(
        "remove\n.param rtop=1k\n{}\nV1 out 0 {{rtop/1000}}\nR1 out 0 1k\n.end",
        plan.to_parser_directive().unwrap()
    ))
    .unwrap();
    deck.spectre_statistics = Default::default();
    assert_eq!(
        engine()
            .run_dc_op(&deck)
            .unwrap()
            .try_voltage_named("out")
            .unwrap(),
        1.
    );
}

#[test]
fn a_deck_without_a_statistics_block_is_untouched_by_coordinate_stamping() {
    let directory = TempDeckDir::new("no_statistics");
    let deck = directory.path().join("plain.cir");
    fs::write(
        &deck,
        "plain divider\n\
         .param rtop=1k\n\
         V1 in 0 1\n\
         R1 in out {rtop}\n\
         R2 out 0 1k\n\
         .TEMP 20 40\n\
         .op\n\
         .end\n",
    )
    .expect("write plain deck");
    let netlist = Netlist::parse_file(&deck).expect("plain deck parses");

    for bits in swept_output_bits(&netlist) {
        let voltage = f64::from_bits(bits);
        assert!(
            (voltage - 0.5).abs() <= 1e-9,
            "a deck with no statistics block must stay nominal, got {voltage}"
        );
    }
}

#[test]
fn a_transient_checkpoint_belongs_to_one_statistical_draw() {
    let dir = TempDeckDir::new("checkpoint");
    let mut deck = swept_statistical_deck(dir.path(), ".tran 100n 1u");
    let axes = vec![("bias".to_string(), 1.), ("temp".to_string(), 27.)];
    deck.spectre_statistical_coordinate =
        Some(rspice_core::netlist::SpectreStatisticalCoordinate {
            seed: 1,
            temperature_celsius: 27.,
            axes,
            ..Default::default()
        });
    let (_, end) = engine()
        .run_tran_checkpointed_with_abort(&deck, 1e-6, 1e-7, &NoAbort)
        .unwrap();
    let saved = end.into_checkpoint().unwrap();
    let resume = |netlist: &Netlist| {
        engine().run_tran_resume_with_abort(netlist, &saved, 2e-6, 1e-7, &NoAbort)
    };
    let draw = deck.spectre_statistical_coordinate.as_mut().unwrap();
    draw.axes.reverse();
    draw.axes[0].0.make_ascii_uppercase();
    deck.spectre_statistics.variations[0].line += 1;
    resume(&deck).unwrap();
    let mut reseeded = deck.clone();
    reseeded
        .spectre_statistical_coordinate
        .as_mut()
        .unwrap()
        .seed += 1;
    deck.spectre_statistics.variations[0].percent = true;
    for changed in [deck, reseeded] {
        let Err(error) = resume(&changed) else {
            panic!("resumed a different statistical draw");
        };
        assert!(error.to_string().contains("different netlist"), "{error}");
    }
}
