//! What each Monte Carlo trial drew, as the trial records it.

use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::monte_carlo::{Distribution, MonteCarloResult};
use rspice_core::engine::{MonteCarloStudyConfig, MonteCarloVariationSource};
use rspice_core::statistical_draws::{DrawDistribution, DrawKind, DrawOwner, DrawSpread};
use rspice_core::{Engine, Netlist, SimulationConfig};

fn engine(workers: usize) -> Engine {
    let mut config = SimulationConfig::default();
    config.resource_limits.max_parallel_workers = workers;
    Engine::new(config)
}

/// `V(out)` of each trial of `study` on `netlist`.
fn measure_out(
    netlist: &Netlist,
    study: &MonteCarloStudyConfig,
    workers: usize,
) -> MonteCarloResult {
    engine(workers)
        .run_monte_carlo_measurements_with_abort(
            netlist,
            study,
            &NoAbort,
            |engine, trial, _, abort| {
                let result = engine.run_dc_op_with_abort(trial, abort)?;
                let node = result
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("out"))
                    .expect("the circuit has an out node");
                Ok(vec![result.node_voltages[node]])
            },
        )
        .expect("the study runs")
}

/// The column of `parameter` owned by `owner`, where the run drew it.
fn column<'a>(result: &'a MonteCarloResult, owner: &DrawOwner, parameter: &str) -> &'a [f64] {
    let draws = result.draws.as_ref().expect("the run records its draws");
    let index = draws
        .quantities
        .iter()
        .position(|quantity| {
            quantity.parameter.eq_ignore_ascii_case(parameter)
                && match (&quantity.owner, owner) {
                    (DrawOwner::Instance(left), DrawOwner::Instance(right))
                    | (DrawOwner::Model(left), DrawOwner::Model(right)) => {
                        left.eq_ignore_ascii_case(right)
                    }
                    (left, right) => left == right,
                }
        })
        .unwrap_or_else(|| panic!("no {parameter} of {owner:?} among {:?}", draws.quantities));
    &draws.columns[index]
}

fn samples(result: &MonteCarloResult) -> &[f64] {
    &result.variables["out"].samples
}

#[test]
fn a_parameter_tolerance_trial_records_the_value_it_solved_with() {
    let netlist =
        Netlist::parse("divider\n.param rval=1k\nV1 in 0 1\nR1 in out {rval}\nR2 out 0 1k\n.end\n")
            .unwrap();
    let mut study = MonteCarloStudyConfig::new(8, 42, vec!["out".into()]);
    study.distribution = Distribution::Gaussian { sigma: 0.1 };
    study.parameter_filter = vec!["rval".into()];
    let result = measure_out(&netlist, &study, 2);
    let draws = result.draws.as_ref().unwrap();
    assert_eq!(draws.trials, (0..8).collect::<Vec<_>>());
    let quantity = &draws.quantities[0];
    assert_eq!(quantity.kind, DrawKind::Process);
    assert_eq!(quantity.owner, DrawOwner::Global);
    assert_eq!(quantity.distribution, DrawDistribution::Gaussian);
    assert_eq!(quantity.spread, DrawSpread::StandardDeviation(100.0));
    assert_eq!((quantity.nominal, quantity.percent), (1000.0, Some(10.0)));
    for (rval, out) in column(&result, &DrawOwner::Global, "rval")
        .iter()
        .zip(samples(&result))
    {
        assert!(
            (out - 1000.0 / (rval + 1000.0)).abs() < 1e-12,
            "{out} from {rval}"
        );
    }
}

/// A supply drawn once for the circuit, a leg resistor and its shunt drawn
/// per instance of their subcircuit, and an element's own value.
const DECK_STATISTICS: &str = "\
deck statistics
.param vsup={agauss(1, 0.05, 1)}
.subckt leg a b
.param rl={agauss(1k, 100, 1)}
R1 a b {rl}
R2 a b {agauss(100k, 5k, 1)}
.ends
V1 in 0 {vsup}
X1 in out leg
X2 out 0 leg
R3 out 0 {agauss(1meg, 50k, 1)}
.end
";

fn deck_study(runs: usize) -> MonteCarloStudyConfig {
    let mut study = MonteCarloStudyConfig::new(runs, 7, vec!["out".into()]);
    study.variation_source = MonteCarloVariationSource::DeckStatistics;
    study
}

#[test]
fn deck_functions_are_recorded_by_the_definition_they_stand_in() {
    let netlist = Netlist::parse(DECK_STATISTICS).unwrap();
    let result = measure_out(&netlist, &deck_study(6), 2);
    let draws = result.draws.as_ref().unwrap();
    assert_eq!(
        draws.unattributed, 0,
        "every draw is named: {:?}",
        draws.quantities
    );
    let supply = column(&result, &DrawOwner::Global, "vsup");
    let leg = |instance: &str, trial: usize| {
        let resistor = column(&result, &DrawOwner::Instance(instance.into()), "rl")[trial];
        let shunt = column(
            &result,
            &DrawOwner::Instance(format!("{instance}.R2")),
            "value",
        )[trial];
        1.0 / (1.0 / resistor + 1.0 / shunt)
    };
    let element = column(&result, &DrawOwner::Instance("R3".into()), "value");
    assert_ne!(
        column(&result, &DrawOwner::Instance("X1".into()), "rl"),
        column(&result, &DrawOwner::Instance("X2".into()), "rl"),
        "each instance draws its own leg"
    );
    for trial in 0..6 {
        let top = leg("X1", trial);
        let lower = 1.0 / (1.0 / leg("X2", trial) + 1.0 / element[trial]);
        let expected = supply[trial] * lower / (top + lower);
        let out = samples(&result)[trial];
        assert!(
            (out - expected).abs() < 1e-9,
            "trial {trial}: {out} != {expected}"
        );
    }
    let kinds = |parameter: &str| {
        draws
            .quantities
            .iter()
            .filter(|quantity| quantity.parameter.eq_ignore_ascii_case(parameter))
            .map(|quantity| quantity.kind)
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds("vsup"), [DrawKind::Process]);
    assert_eq!(kinds("rl"), [DrawKind::Mismatch, DrawKind::Mismatch]);
    let leg = draws
        .quantities
        .iter()
        .find(|quantity| quantity.parameter.eq_ignore_ascii_case("rl"))
        .unwrap();
    assert_eq!(leg.spread, DrawSpread::StandardDeviation(100.0));
    assert_eq!(leg.nominal, 1000.0);
}

#[test]
fn a_model_card_records_the_parameters_it_draws() {
    let netlist = Netlist::parse(
        "model statistics\n.model nm nmos level=1 vto={agauss(0.7, 0.1, 1)} kp=200u\nM1 out g 0 0 nm w=10u l=1u\nR1 vdd out 10k\nV1 vdd 0 3\nV2 g 0 1.2\n.end\n",
    )
    .unwrap();
    let result = measure_out(&netlist, &deck_study(4), 1);
    let vto = column(&result, &DrawOwner::Model("nm".into()), "vto");
    assert!(vto.windows(2).any(|pair| pair[0] != pair[1]));
    let draws = result.draws.as_ref().unwrap();
    let quantity = &draws.quantities[0];
    assert_eq!((quantity.kind, quantity.nominal), (DrawKind::Process, 0.7));
}

#[test]
fn every_trial_alone_draws_and_measures_what_it_did_in_its_run() {
    let netlist = Netlist::parse(DECK_STATISTICS).unwrap();
    let whole = measure_out(&netlist, &deck_study(6), 2);
    let again = measure_out(&netlist, &deck_study(6), 1);
    assert_eq!(whole.draws, again.draws, "one seed draws one run");
    let whole_draws = whole.draws.as_ref().unwrap();
    for trial in [0, 3, 5] {
        let mut study = deck_study(1);
        study.first_trial = trial;
        let alone = measure_out(&netlist, &study, 1);
        assert_eq!(
            samples(&alone)[0].to_bits(),
            samples(&whole)[trial].to_bits(),
            "trial {trial} measured alone"
        );
        let alone_draws = alone.draws.as_ref().unwrap();
        assert_eq!(alone_draws.trials, [trial]);
        assert_eq!(alone_draws.quantities, whole_draws.quantities);
        assert_eq!(alone_draws.row(trial), whole_draws.row(trial));
    }
}

#[test]
fn native_statistics_record_process_once_and_mismatch_per_instance() {
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let fixture = Fixture(
        std::env::temp_dir().join(format!("rspice_mc_draws_{}_{nonce}", std::process::id())),
    );
    std::fs::create_dir(&fixture.0).unwrap();
    std::fs::write(
        fixture.0.join("process.scs"),
        "simulator lang=spectre\nstatistics {\nprocess {\nvary rtop dist=gauss std=100\n}\nmismatch {\nvary dleg dist=gauss std=20\n}\n}\n",
    )
    .unwrap();
    let netlist = Netlist::parse_with_path(
        "native statistics\n.param rtop=1k dleg=0\n.include \"process.scs\"\n.subckt leg a b\nR1 a b {1k + dleg}\n.ends\nV1 in 0 1\nR0 in mid {rtop}\nX1 mid out leg\nX2 out 0 leg\n.end\n",
        &fixture.0.join("divider.cir"),
    )
    .unwrap();
    let study = MonteCarloStudyConfig::new(5, 11, vec!["out".into()]);
    let result = measure_out(&netlist, &study, 2);
    let draws = result.draws.as_ref().unwrap();
    let process: Vec<_> = draws
        .quantities
        .iter()
        .filter(|quantity| quantity.kind == DrawKind::Process)
        .collect();
    assert_eq!(process.len(), 1, "{:?}", draws.quantities);
    assert_eq!(process[0].spread, DrawSpread::StandardDeviation(100.0));
    let rtop = column(&result, &DrawOwner::Global, "rtop");
    let top = column(&result, &DrawOwner::Instance("X1".into()), "dleg");
    let bottom = column(&result, &DrawOwner::Instance("X2".into()), "dleg");
    assert_ne!(top, bottom, "each instance draws its own mismatch");
    for trial in 0..5 {
        let upper = 1000.0 + top[trial];
        let lower = 1000.0 + bottom[trial];
        let expected = lower / (rtop[trial] + upper + lower);
        let out = samples(&result)[trial];
        assert!(
            (out - expected).abs() < 1e-9,
            "trial {trial}: {out} != {expected}"
        );
    }
    let mut alone = study.clone();
    alone.first_trial = 3;
    alone.num_runs = 1;
    let alone = measure_out(&netlist, &alone, 1);
    assert_eq!(samples(&alone)[0].to_bits(), samples(&result)[3].to_bits());
    assert_eq!(alone.draws.as_ref().unwrap().row(3), draws.row(3));
}
