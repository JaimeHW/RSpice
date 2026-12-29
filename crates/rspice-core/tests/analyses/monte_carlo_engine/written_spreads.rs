//! The spreads a circuit writes vary in every trial by exactly what is
//! written, and nothing else does unless the study asks for it.

use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::monte_carlo::{Distribution, MonteCarloResult, NOTHING_VARIES};
use rspice_core::engine::{GenericSpread, MonteCarloRunConfig, MonteCarloStudyConfig};
use rspice_core::netlist::AnalysisCommand;
use rspice_core::statistical_draws::DrawOwner;
use rspice_core::{Engine, Netlist, SimulationConfig, SimulationError};

/// `runs` trials that ask for no spread beside the circuit's own.
fn trials(runs: usize) -> MonteCarloRunConfig<'static> {
    MonteCarloRunConfig {
        first_trial: 0,
        num_runs: runs,
        seed: 1,
        distribution: Distribution::Gaussian { sigma: 0.01 },
        generic_spread: GenericSpread::default(),
        parameter_filter: None,
        environment: None,
        settled: None,
    }
}

fn try_run(
    deck: &str,
    study: &MonteCarloRunConfig<'_>,
    workers: usize,
) -> Result<MonteCarloResult, SimulationError> {
    let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("{deck}\n{error}"));
    let mut config = SimulationConfig::default();
    config.resource_limits.max_parallel_workers = workers;
    Engine::new(config).run_monte_carlo_voltages_with_abort(&netlist, study, &NoAbort)
}

fn run(deck: &str, study: &MonteCarloRunConfig<'_>) -> MonteCarloResult {
    let result = try_run(deck, study, 2).unwrap_or_else(|error| panic!("{deck}\n{error}"));
    assert_eq!(result.num_failures, 0, "{deck}");
    result
}

fn at<'a>(result: &'a MonteCarloResult, node: &str) -> &'a [f64] {
    &result.variables[&format!("V({})", node.to_uppercase())].samples
}

/// How far two samples move together, from -1 to 1.
fn correlation(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len() as f64;
    let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
    let sum = |x: &[f64], mx: f64, y: &[f64], my: f64| {
        x.iter()
            .zip(y)
            .map(|(x, y)| (x - mx) * (y - my))
            .sum::<f64>()
    };
    sum(a, ma, b, mb) / (sum(a, ma, a, ma) * sum(b, mb, b, mb)).sqrt()
}

fn constant(values: &[f64]) -> bool {
    values.windows(2).all(|pair| pair[0] == pair[1])
}

fn words(result: &MonteCarloResult) -> Vec<String> {
    result.variation_report()
}

/// A law's sigma and kurtosis, in units of the size written.
#[derive(Clone, Copy)]
struct Law {
    sigma: f64,
    kurtosis: f64,
}

const NORMAL: Law = Law {
    sigma: 1.0,
    kurtosis: 3.0,
};
/// Uniform over plus or minus the size: 1/sqrt(3), and 9/5.
const UNIFORM: Law = Law {
    sigma: 0.577_350_269_189_625_8,
    kurtosis: 1.8,
};
/// A normal law cut off at three sigma. With p = 2 Phi(3) - 1 = 0.9973002039
/// and f = phi(3) = 0.0044318484 its variance is 1 - 6 f / p and its fourth
/// moment 3 (1 - 6 f / p) - 54 f / p.
const CUT_NORMAL: Law = Law {
    sigma: 0.986_578_2,
    kurtosis: 2.828_9,
};

/// The mean and the deviation of `values` are those of a law about `mean`
/// with the deviation `size * law.sigma`, each within four of the standard
/// errors a sample of this many has.
fn follows(what: &str, values: &[f64], mean: f64, size: f64, law: Law) {
    let n = values.len() as f64;
    let sigma = size * law.sigma;
    let found = values.iter().sum::<f64>() / n;
    let variance = values.iter().map(|v| (v - found).powi(2)).sum::<f64>() / (n - 1.0);
    assert!(
        (found - mean).abs() < 4.0 * sigma / n.sqrt(),
        "{what}: mean {found} against {mean}"
    );
    let error = ((law.kurtosis - 1.0) / (4.0 * n)).sqrt();
    assert!(
        (variance.sqrt() / sigma - 1.0).abs() < 4.0 * error,
        "{what}: sigma {} against {sigma}",
        variance.sqrt()
    );
}

#[test]
fn every_way_to_write_a_spread_varies_the_circuit_by_its_law() {
    // V(b) is 1 mA through 1 kOhm, and V(c) is 5 V less 1 kOhm times the gain
    // times 10 uA.
    let resistor = |line: &str| format!("one resistor\nI1 0 b 1m\n{line}\n.end\n");
    let transistor = |card: &str| {
        format!("one transistor\nVCC v 0 5\nRC v b 1k\nQ1 b x 0 qn\nIB 0 x 10u\n{card}\n.end\n")
    };
    for (deck, mean, size, law) in [
        (resistor("R1 b 0 {agauss(1k,50,1)}"), 1.0, 0.05, NORMAL),
        (resistor("R1 b 0 {agauss(1k,150,3)}"), 1.0, 0.05, NORMAL),
        (resistor("R1 b 0 {gauss(1k,0.05,1)}"), 1.0, 0.05, NORMAL),
        (resistor("R1 b 0 {1k*(1+gauss(0.05))}"), 1.0, 0.05, NORMAL),
        (resistor("R1 b 0 {1k*(1+flat(0.05))}"), 1.0, 0.05, UNIFORM),
        (resistor("R1 b 0 {mc(1k,0.05)}"), 1.0, 0.05, UNIFORM),
        (resistor("R1 b 0 {aunif(1k,50)}"), 1.0, 0.05, UNIFORM),
        (
            resistor(".param r0=agauss(1k,50,1) r1={2*r0}\nR1 b 0 {r1/2}"),
            1.0,
            0.05,
            NORMAL,
        ),
        // Left to the build of the circuit, which knows the temperature.
        (
            resistor("R1 b 0 {agauss(1k,50,1)*(1+0*temper)}"),
            1.0,
            0.05,
            NORMAL,
        ),
        (
            resistor("R1 b 0 rm 1k\n.model rm r(r=1 dev=5%)"),
            1.0,
            0.05,
            UNIFORM,
        ),
        (
            resistor("R1 b 0 rm 1k\n.model rm r(r=1 lot=5%)"),
            1.0,
            0.05,
            UNIFORM,
        ),
        (
            resistor("R1 b 0 rm 1k\n.model rm r(r=1 dev=0.05)"),
            1.0,
            0.05,
            UNIFORM,
        ),
        (
            resistor("R1 b 0 rm 1k\n.model rm r(r=1 dev/gauss=5%)"),
            1.0,
            0.05,
            CUT_NORMAL,
        ),
        (
            resistor("R1 b 0 rm 1k\n.model rm r(r=1 dev=5%)\n.options distribution=gauss"),
            1.0,
            0.05,
            CUT_NORMAL,
        ),
        // Two equal steps at the ends: uniform over 0.5 to 1 on either side,
        // with a variance of 7/12 and a fourth moment of 31/80.
        (
            resistor(
                "R1 b 0 rm 1k\n.model rm r(r=1 lot/two=5%)\n\
                 .distribution two (-1,1) (-.5,1) (-.5,0) (.5,0) (.5,1) (1,1)",
            ),
            1.0,
            0.05,
            Law {
                sigma: 0.763_762_615_825_973_4,
                kurtosis: 31.0 / 80.0 / (7.0 / 12.0 * 7.0 / 12.0),
            },
        ),
        (
            transistor(".model qn npn(bf={agauss(100,30,3)})"),
            4.0,
            0.1,
            NORMAL,
        ),
        // The same inside a subcircuit, each written where it can be.
        (
            resistor("X1 b cell\n.subckt cell x\nR1 x 0 {agauss(1k,50,1)}\n.ends"),
            1.0,
            0.05,
            NORMAL,
        ),
        (
            resistor("X1 b cell\n.subckt cell x\n.param p={mc(1k,0.05)}\nR1 x 0 {p}\n.ends"),
            1.0,
            0.05,
            UNIFORM,
        ),
        (
            resistor("X1 b cell p={mc(1k,0.05)}\n.subckt cell x p=1\nR1 x 0 {p}\n.ends"),
            1.0,
            0.05,
            UNIFORM,
        ),
        (
            resistor(
                "X1 b cell\n.subckt cell x\nR1 x 0 rm 1k\n\
                 .model rm r(r={1+flat(0.05)})\n.ends",
            ),
            1.0,
            0.05,
            UNIFORM,
        ),
        (
            transistor(".param b0=agauss(100,30,3)\n.model qn npn(bf={b0})"),
            4.0,
            0.1,
            NORMAL,
        ),
        (
            transistor(".model qn npn(bf={mc(100,0.1)})"),
            4.0,
            0.1,
            UNIFORM,
        ),
        (
            transistor(".model qn npn(bf=100 dev=10%)"),
            4.0,
            0.1,
            UNIFORM,
        ),
    ] {
        let result = run(&deck, &trials(2000));
        follows(&deck, at(&result, "b"), mean, size, law);
        assert_eq!(words(&result).len(), 1, "{deck}{:?}", words(&result));
    }
}

/// Two branches of one circuit, each a current through a resistor of `card`.
fn branches(card: &str) -> String {
    format!("two branches\nI1 0 a 1m\nR1 a 0 rm 1k\nI2 0 b 1m\nR2 b 0 rm 1k\n{card}\n.end\n")
}

#[test]
fn a_lot_moves_all_devices_of_a_model_alike_and_dev_each_by_itself() {
    let difference = |result: &MonteCarloResult| -> Vec<f64> {
        at(result, "a")
            .iter()
            .zip(at(result, "b"))
            .map(|(a, b)| a - b)
            .collect()
    };
    let lot = run(&branches(".model rm r(r=1 lot=10%)"), &trials(400));
    assert!(!constant(at(&lot, "a")));
    assert!(difference(&lot).iter().all(|difference| *difference == 0.0));
    // The difference of two independent uniform laws is a triangle, whose
    // kurtosis is 12/5.
    let triangle = Law {
        sigma: std::f64::consts::SQRT_2 * UNIFORM.sigma,
        kurtosis: 2.4,
    };
    for card in [
        ".model rm r(r=1 dev=2%)",
        ".model rm r(r=1 lot=10% dev=2%)",
        ".model rm r(r=1 dev=2% lot=10%)",
    ] {
        let result = run(&branches(card), &trials(2000));
        follows(card, &difference(&result), 0.0, 0.02, triangle);
    }
    // Both numbers are added: 10 % and 2 % reach 12 % together, never more.
    let both = run(&branches(".model rm r(r=1 lot=10% dev=2%)"), &trials(2000));
    let reach = at(&both, "a").iter().map(|v| (v - 1.0).abs());
    let widest = reach.fold(0.0, f64::max);
    assert!(widest > 0.1 && widest <= 0.12 + 1e-12, "{widest}");
    assert_eq!(
        words(&both),
        [
            "RM R: uniform, plus or minus 10 %, once for all devices of the model",
            "RM R: uniform, plus or minus 2 %, for each device",
        ]
    );
}

/// The relative deviations the trials recorded for `parameter` of `owner`.
fn deviations(result: &MonteCarloResult, owner: &DrawOwner, parameter: &str) -> Vec<f64> {
    let draws = result.draws.as_ref().expect("the study records its draws");
    let same = |found: &DrawOwner| match (found, owner) {
        (DrawOwner::Instance(a), DrawOwner::Instance(b))
        | (DrawOwner::Model(a), DrawOwner::Model(b)) => a.eq_ignore_ascii_case(b),
        (a, b) => a == b,
    };
    let column = draws
        .quantities
        .iter()
        .position(|quantity| quantity.parameter == parameter && same(&quantity.owner))
        .unwrap_or_else(|| panic!("no {parameter} of {owner:?} in {:?}", draws.quantities));
    let nominal = draws.quantities[column].nominal;
    draws.columns[column]
        .iter()
        .map(|value| value / nominal - 1.0)
        .collect()
}

#[test]
fn a_generator_number_ties_what_names_it() {
    let agree = |left: &[f64], right: &[f64]| {
        left.iter()
            .zip(right)
            .all(|(left, right)| (left - right).abs() < 1e-12)
    };
    // A LOT number is one for every model that names it.
    let lots = |numbers: [&str; 2]| {
        format!(
            "two models\nI1 0 a 1m\nR1 a 0 one 1k\nI2 0 b 1m\nR2 b 0 two 1k\n\
             .model one r(r=1 lot{}=10%)\n.model two r(r=2 lot{}=10%)\n.end\n",
            numbers[0], numbers[1]
        )
    };
    for (numbers, tied) in [
        (["/2", "/2"], true),
        (["/2", "/3"], false),
        (["", ""], false),
    ] {
        let result = run(&lots(numbers), &trials(20));
        let twice: Vec<f64> = at(&result, "a").iter().map(|v| 2.0 * v).collect();
        assert_eq!(agree(&twice, at(&result, "b")), tied, "{numbers:?}");
    }
    // A DEV number is one for the parameters of each device alone.
    let result = run(
        &branches(".model rm r(r=1 dev/4=10% tc1=1m dev/4=10%)"),
        &trials(20),
    );
    let of = |device: &str, parameter: &str| {
        deviations(&result, &DrawOwner::Instance(device.into()), parameter)
    };
    assert!(agree(&of("R1", "R DEV"), &of("R1", "TC1 DEV")));
    assert!(agree(&of("R2", "R DEV"), &of("R2", "TC1 DEV")));
    assert!(!agree(&of("R1", "R DEV"), &of("R2", "R DEV")));
    let result = run(
        &branches(".model rm r(r=1 dev=10% tc1=1m dev=10%)"),
        &trials(20),
    );
    let of = |parameter: &str| deviations(&result, &DrawOwner::Instance("R1".into()), parameter);
    assert!(!agree(&of("R DEV"), &of("TC1 DEV")));
}

#[test]
fn a_worst_case_study_takes_the_ends_of_every_tolerance() {
    let study = MonteCarloRunConfig {
        distribution: Distribution::WorstCase { tolerance: 0.0 },
        ..trials(64)
    };
    let result = run(&branches(".model rm r(r=1 lot/gauss=10% dev=5%)"), &study);
    let ends = [0.85, 0.95, 1.05, 1.15];
    for node in ["a", "b"] {
        let values = at(&result, node);
        for value in values {
            assert!(ends.iter().any(|end| (value - end).abs() < 1e-9), "{value}");
        }
        for end in ends {
            assert!(values.iter().any(|value| (value - end).abs() < 1e-9));
        }
    }
    assert_eq!(
        words(&result)[0],
        "RM R: one of the two ends, plus or minus 10 %, once for all devices of the model"
    );
}

#[test]
fn a_tolerance_that_cannot_be_drawn_is_refused_by_model_and_parameter() {
    let refusal = |card: &str| {
        let deck = branches(card);
        match Netlist::parse(&deck) {
            Err(error) => error.to_string(),
            Ok(_) => try_run(&deck, &trials(2), 1).unwrap_err().to_string(),
        }
    };
    for (card, names) in [
        (".model rm r(r=1 dev/odd=5%)", ["RM", "ODD", "R "]),
        (".model rm r(r=1 dev=-5%)", ["RM", "-5", "R "]),
        (".model rm r(r=1 lot/12=5%)", ["RM", "12", "R "]),
        (
            ".model rm r(r=1 file=\"a\" dev=5%)",
            ["RM", "FILE", "NOT A NUMBER"],
        ),
    ] {
        let error = refusal(card).to_uppercase();
        for name in names {
            assert!(error.contains(name), "{card}: {error}");
        }
    }
}

#[test]
fn without_a_study_a_tolerance_changes_nothing() {
    let solve = |card: &str| {
        let netlist = Netlist::parse(&branches(card)).unwrap();
        Engine::default().run_dc_op(&netlist).unwrap().node_voltages
    };
    assert_eq!(
        solve(".model rm r(r=1.5 lot=10% dev=5% tc1=1m dev/3/gauss=2u)"),
        solve(".model rm r(r=1.5 tc1=1m)")
    );
}

/// A circuit with a spread of its own, `own`, beside the plain parameters its
/// supply and its second branch are made of.
fn mixture(own: &str) -> String {
    format!(
        "own and plain\n.param vs=2 rp=1k\nV1 s 0 {{vs}}\nI2 0 p 1m\nR2 p 0 {{rp}}\n\
         I1 0 b 1m\n{own}\n.end\n"
    )
}

#[test]
fn the_circuit_decides_what_varies() {
    let own = mixture("R1 b 0 {agauss(1k,50,1)}");
    let result = run(&own, &trials(50));
    assert!(constant(at(&result, "s")) && constant(at(&result, "p")));
    assert!(!constant(at(&result, "b")));

    // Asked for, the parameters move too, and the resistor by its own law.
    let asked = MonteCarloRunConfig {
        generic_spread: GenericSpread::Requested,
        ..trials(50)
    };
    let all = run(&own, &asked);
    assert!(!constant(at(&all, "s")) && !constant(at(&all, "p")));
    assert_eq!(at(&all, "b"), at(&result, "b"));
    let names = ["RP".to_owned()];
    let named = run(
        &own,
        &MonteCarloRunConfig {
            parameter_filter: Some(&names),
            ..trials(50)
        },
    );
    assert!(constant(at(&named, "s")) && !constant(at(&named, "p")));
    assert_eq!(at(&named, "b"), at(&result, "b"));
    assert_eq!(words(&named).len(), 2, "{:?}", words(&named));

    // A circuit with none has its parameters varied by 1 %.
    let none = run(&mixture("R1 b 0 1k"), &trials(2000));
    follows("rp", at(&none, "p"), 1.0, 0.01, NORMAL);
    follows("vs", at(&none, "s"), 2.0, 0.02, NORMAL);
    assert_eq!(
        words(&none),
        [
            "RP: Gaussian, 1 % (1 sigma), once for the circuit",
            "VS: Gaussian, 1 % (1 sigma), once for the circuit",
        ]
    );
}

/// A library brings spreads for parts the circuit does not use. They are not
/// the circuit's own, so its parameters vary as if they were not there.
#[test]
fn a_spread_no_device_reads_is_not_the_circuits_own() {
    let library = ".param spare=agauss(1,0.1,1) made={2*spare}\n\
         .model qx npn(bf={agauss(100,10,1)} dev=5% is={1f*spare})\n\
         .subckt unused a b\n.param inner={agauss(1,0.1,1)}\nRU a b {1k*inner}\n.ends\n";
    let plain = mixture("R1 b 0 1k");
    let with_library = mixture(&format!("R1 b 0 1k\n{library}"));
    let reference = run(&plain, &trials(20));
    let result = run(&with_library, &trials(20));
    // The library's own parameters are plain to the study only when it can
    // vary them, and these it cannot: they have a spread.
    assert_eq!(words(&result), words(&reference));
    assert_eq!(at(&result, "p"), at(&reference, "p"));

    // Read by a device, the same spread is the circuit's own.
    let used = mixture(&format!("R1 b 0 {{1k*made}}\n{library}"));
    let result = run(&used, &trials(20));
    assert!(constant(at(&result, "p")) && !constant(at(&result, "b")));
}

#[test]
fn a_named_parameter_with_a_spread_of_its_own_is_refused_with_its_place() {
    let deck = "refused\n.param r0=agauss(1k,50,1)\n.param r1={2*r0} plain=1\nI1 0 b {plain}\n\
                R1 b 0 {r1}\n.end\n";
    for name in ["r0", "R1"] {
        let names = [name.to_owned()];
        let study = MonteCarloRunConfig {
            parameter_filter: Some(&names),
            ..trials(3)
        };
        let error = try_run(deck, &study, 1).unwrap_err().to_string();
        for part in [&name.to_uppercase(), "R0", "line 2"] {
            assert!(error.contains(part), "{error}");
        }
    }
}

/// What shares one number: what reads one parameter, the devices of one
/// model, and the devices of one model inside each instance.
#[test]
fn a_spread_is_drawn_once_where_it_is_written() {
    let four = |lines: &str| {
        format!("sharing\nI1 0 a 1m\nI2 0 b 1m\nI3 0 c 1m\nI4 0 d 1m\n{lines}\n.end\n")
    };
    let compare = |lines: &str, together: [bool; 3]| {
        let result = try_run(&four(lines), &trials(10), 1).unwrap();
        assert_eq!(result.num_failures, 0, "{lines}");
        for (pair, same) in [("a", "b"), ("c", "d"), ("a", "c")].iter().zip(together) {
            assert_eq!(
                at(&result, pair.0) == at(&result, pair.1),
                same,
                "{pair:?} in {lines}"
            );
            assert!(!constant(at(&result, pair.0)));
        }
    };
    compare(
        "R1 a 0 {mc(1k,0.1)}\nR2 b 0 {mc(1k,0.1)}\n.param p={mc(1k,0.1)}\nR3 c 0 {p}\nR4 d 0 {p}",
        [false, true, false],
    );
    let model = ".model rm r(r={1+flat(0.1)})";
    compare(
        &format!("{model}\nR1 a 0 rm 1k\nR2 b 0 rm 1k\nR3 c 0 rm 1k\nR4 d 0 rm 1k"),
        [true, true, true],
    );
    compare(
        &format!(
            ".subckt cell x y\n{model}\nR1 x 0 rm 1k\nR2 y 0 rm 1k\n.ends\nX1 a b cell\nX2 c d cell"
        ),
        [true, true, false],
    );
    // A value that waits for the temperature is still drawn once.
    let model = ".model rm r(r={(1+flat(0.1))*(1+0*temper)})";
    compare(
        &format!("{model}\nR1 a 0 rm 1k\nR2 b 0 rm 1k\nR3 c 0 rm 1k\nR4 d 0 rm 1k"),
        [true, true, true],
    );
}

/// A parameter, a model and an element that each write a spread draw numbers
/// of their own, wherever the lines stand.
#[test]
fn spreads_written_in_different_places_are_independent() {
    const TRIALS: usize = 1000;
    let deck = "independent\n.model rm r(r={agauss(1,0.05,1)})\n\
        .model rn r(r={agauss(1,0.05,1)*(1+0*temper)})\n\
        .subckt cell x\n.model rs r(r={agauss(1,0.05,1)})\nR1 x 0 rs 1k\n.ends\n\
        I1 0 a 1m\nI2 0 b 1m\nI3 0 c 1m\nI4 0 d 1m\nI5 0 e 1m\n\
        R1 a 0 rm 1k\nR2 b 0 rn 1k\nR3 c 0 {agauss(1k,50,1)}\nX4 d cell\n\
        R5 e 0 {agauss(1k,50,1)*(1+0*temper)}\n.end\n";
    let result = run(deck, &trials(TRIALS));
    let nodes = ["a", "b", "c", "d", "e"];
    for (index, first) in nodes.iter().enumerate() {
        follows(first, at(&result, first), 1.0, 0.05, NORMAL);
        for second in &nodes[index + 1..] {
            // The correlation of independent samples has the deviation
            // 1 / sqrt(n).
            let found = correlation(at(&result, first), at(&result, second));
            assert!(
                found.abs() < 4.0 / (TRIALS as f64).sqrt(),
                "V({first}) and V({second}): {found}"
            );
        }
    }
}

/// A model inside a subcircuit with both a drawn expression and tolerances,
/// used twice in each instance and scaled by `m`.
#[test]
fn a_mixed_model_in_a_scaled_subcircuit_is_the_same_however_it_is_run() {
    let deck = "mixed\n.options temp=127 tnom=27\n.subckt cell x y\n\
        .model rm r(r={agauss(1,0.05,1)} tc1=10m lot=10% dev=20%)\n\
        R1 x 0 rm 1k\nR2 y 0 rm 1k\n.ends\n\
        I1 0 a 1m\nI2 0 b 1m\nI3 0 c 1m\nI4 0 d 1m\n\
        X1 a b cell m=2\nX2 c d cell m=2\n.end\n";
    let whole = run(deck, &trials(12));
    // Each voltage follows from the numbers its trial recorded: 1 mA through
    // half of 1 kOhm times r times 1 + 100 K times tc1.
    let lot = deviations(&whole, &DrawOwner::Model("cell::rm".into()), "TC1 LOT");
    for (node, instance, device) in [
        ("a", "X1", "X1.R1"),
        ("b", "X1", "X1.R2"),
        ("c", "X2", "X2.R1"),
        ("d", "X2", "X2.R2"),
    ] {
        let dev = deviations(&whole, &DrawOwner::Instance(device.into()), "TC1 DEV");
        let r = deviations(&whole, &DrawOwner::Instance(format!("{instance}.rm")), "R");
        for (trial, value) in at(&whole, node).iter().enumerate() {
            let tc1 = 0.01 * (1.0 + lot[trial] + dev[trial]);
            let expected = 0.5 * (1.0 + r[trial]) * (1.0 + 100.0 * tc1);
            assert!(
                (value - expected).abs() < 1e-9,
                "trial {trial}, V({node}): {value} against {expected}"
            );
        }
    }
    assert_eq!(
        words(&whole),
        [
            "cell::RM TC1: uniform, plus or minus 10 %, once for all devices of the model",
            "cell::RM TC1: uniform, plus or minus 20 %, for each device",
            "X1.RM R: Gaussian, 0.05 (1 sigma), for this instance alone",
            "X2.RM R: Gaussian, 0.05 (1 sigma), for this instance alone",
        ]
    );
    let nodes = ["a", "b", "c", "d"];
    let bits = |result: &MonteCarloResult| {
        nodes.map(|node| {
            at(result, node)
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>()
        })
    };
    for workers in [1, 4] {
        assert_eq!(
            bits(&try_run(deck, &trials(12), workers).unwrap()),
            bits(&whole)
        );
    }
    let netlist = Netlist::parse(deck).unwrap();
    let (settled, own) = Engine::default()
        .settle_monte_carlo_spreads(
            &netlist,
            &MonteCarloStudyConfig::new(12, 1, Vec::new()),
            &NoAbort,
        )
        .unwrap();
    assert!(own && settled.functions && !settled.parameters);
    for settled in [None, Some(settled)] {
        let mut joined = nodes.map(|_| Vec::new());
        for (first_trial, num_runs) in [(0, 5), (5, 1), (6, 6)] {
            let part = run(
                deck,
                &MonteCarloRunConfig {
                    first_trial,
                    settled,
                    ..trials(num_runs)
                },
            );
            for (joined, part) in joined.iter_mut().zip(bits(&part)) {
                joined.extend(part);
            }
        }
        assert_eq!(joined, bits(&whole), "{settled:?}");
    }
}

/// A trial solved by itself, from what the study settled, draws the spreads
/// of a model written inside a subcircuit as the whole study does.
#[test]
fn a_trial_by_itself_draws_the_spreads_of_a_model_inside_a_subcircuit() {
    let supply = "I1 0 a 1m\nI2 0 b 1m\nX1 a cell\nX2 b cell";
    let decks = [
        format!("{supply}\n.subckt cell x\n.model rm r(r=1 dev=20%)\nR1 x 0 rm 1k\n.ends"),
        format!("{supply}\n.subckt cell x\n.model rm r(r=1 lot=20%)\nR1 x 0 rm 1k\n.ends"),
        format!(
            "{supply} w=10\n.subckt cell x w=20\n.model rm r(r=1 dev={{w}}%)\n\
             R1 x 0 rm 1k\n.ends"
        ),
        format!(
            "{supply}\n.subckt cell x\nX3 x inner\n.subckt inner y\n\
             .model rm r(r=1 dev=20%)\nR1 y 0 rm 1k\n.ends\n.ends"
        ),
    ];
    for body in decks {
        let deck = format!("inside\n{body}\n.end\n");
        let whole = run(&deck, &trials(6));
        let (settled, own) = Engine::default()
            .settle_monte_carlo_spreads(
                &Netlist::parse(&deck).unwrap(),
                &MonteCarloStudyConfig::new(6, 1, Vec::new()),
                &NoAbort,
            )
            .unwrap();
        assert!(own, "{deck}");
        for node in ["a", "b"] {
            assert!(!constant(at(&whole, node)), "{deck}");
        }
        for first_trial in 0..6 {
            let single = run(
                &deck,
                &MonteCarloRunConfig {
                    first_trial,
                    settled: Some(settled),
                    ..trials(1)
                },
            );
            for node in ["a", "b"] {
                assert_eq!(
                    at(&single, node)[0].to_bits(),
                    at(&whole, node)[first_trial].to_bits(),
                    "trial {first_trial}, V({node})\n{deck}"
                );
            }
        }
    }
}

#[test]
fn a_study_of_a_circuit_that_varies_nothing_says_so() {
    let result = run("fixed\nI1 0 b 1m\nR1 b 0 1k\n.end\n", &trials(3));
    assert_eq!(words(&result), [NOTHING_VARIES]);
}

/// Which `.MC` cards ask for the spread of the parameters.
#[test]
fn a_card_asks_for_the_generic_spread_where_it_names_one() {
    for (options, asked) in [
        ("seed=1", false),
        ("start 3 confidence 90", false),
        ("gauss 0.05", true),
        ("dist uniform", true),
        ("spread 0.1", true),
        ("worstcase 0.1", true),
        ("params r0", true),
    ] {
        let deck = format!("card\n.param r0=1k\nI1 0 b 1m\nR1 b 0 {{r0}}\n.mc 5 {options}\n.end\n");
        let netlist = Netlist::parse(&deck).unwrap();
        let AnalysisCommand::MonteCarlo(card) = &netlist.analyses[0] else {
            panic!("{:?}", netlist.analyses)
        };
        let study = MonteCarloRunConfig::from_card(card, 1);
        assert_eq!(
            study.generic_spread == GenericSpread::Requested,
            asked,
            "{options}"
        );
    }
}
