//! `.model` cards of RSpice's functional parts, `.model LM317
//! RSPICE_FN_LINREG(TYPE=1 VREF=1.25)`: an `X` line that names one runs the
//! part with the card's values, and everything that varies a model card or a
//! circuit varies it.

use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::monte_carlo::{Distribution, MonteCarloResult};
use rspice_core::engine::{Engine, GenericSpread, MonteCarloRunConfig, StepPlanLimits};
use rspice_core::netlist::{AnalysisCommand, Netlist};
use rspice_core::solver::SimulationResult;

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("{deck}\n{error}"))
}

fn operating_point(deck: &str) -> SimulationResult {
    Engine::default()
        .run_dc_op(&parse(deck))
        .unwrap_or_else(|error| panic!("{deck}\n{error}"))
}

fn voltage(result: &SimulationResult, node: &str) -> f64 {
    result
        .try_voltage_named(node)
        .unwrap_or_else(|| panic!("no V({node})"))
}

/// Two adjustable regulators, one at its reference and one set to about 5 V.
const BENCH: &str = "V1 in 0 12\nX1 in 0 a REG\nR1 a 0 100\n\
                     X2 in adj b REG\nR2 b adj 240\nR3 adj 0 720\n";

/// `BENCH` with a card of these values, and with the values on its lines.
fn card_and_lines(values: &str, cards: &str) -> [String; 2] {
    [
        format!("card\n{BENCH}{cards}.model REG RSPICE_FN_LINREG({values})\n.end\n"),
        format!(
            "lines\n{}{cards}.end\n",
            BENCH.replace(" REG\n", &format!(" RSPICE_FN_LINREG {values}\n"))
        ),
    ]
}

const VALUES: &str = "TYPE=1 VREF=1.25 TCV2=-960n IOUT=1.5 VDO=2.25 LREG=1m ILIM=2.35 VHALF=23.4 \
                      PSRR=78 IADJ=50u IMIN=1.15m KMIN=50m";

/// `VALUES` with `setting` at `value`.
fn values_with(setting: &str, value: f64) -> String {
    let others = VALUES
        .split_whitespace()
        .filter(|written| !written.starts_with(&format!("{setting}=")))
        .collect::<Vec<_>>();
    format!("{} {setting}={value:e}", others.join(" "))
}

#[test]
fn a_device_on_a_part_solves_as_the_part_with_its_values_does() {
    for cards in ["", ".temp -40\n", ".temp 125\n"] {
        let [card, lines] = card_and_lines(VALUES, cards);
        let (card, lines) = (operating_point(&card), operating_point(&lines));
        assert_eq!(card.node_names, lines.node_names);
        assert_eq!(card.branch_names, lines.branch_names);
        assert_eq!(card.node_voltages, lines.node_voltages, "{cards}");
        assert_eq!(card.branch_currents, lines.branch_currents, "{cards}");
        assert!((voltage(&card, "a") - 1.25).abs() < 0.03, "{cards}");
        assert!((voltage(&card, "b") - 5.0).abs() < 0.15, "{cards}");
    }
}

/// The card is one model: a sweep of its value moves every device on it, by
/// what a card of that value gives. The part has a value for what the card
/// leaves out.
#[test]
fn a_sweep_of_the_cards_value_moves_its_devices() {
    let [deck, _] = card_and_lines(VALUES, "");
    for (setting, from, to) in [
        ("VREF", 1.2, 1.3),
        ("IADJ", 0.0, 100e-6),
        ("KADJ", 0.0, 0.1),
    ] {
        let swept = Engine::default()
            .run_dc_sweep(
                &parse(&deck),
                &format!("REG:{setting}"),
                from,
                to,
                to - from,
            )
            .unwrap_or_else(|error| panic!("{setting}: {error}"));
        assert_eq!(swept.len(), 2);
        for (value, result) in &swept {
            let [written, _] = card_and_lines(&values_with(setting, *value), "");
            let written = operating_point(&written);
            for node in ["a", "b"] {
                let difference = voltage(result, node) - voltage(&written, node);
                assert!(difference.abs() < 1e-6, "{setting}={value}, V({node})");
            }
        }
        let moved = |node: &str| voltage(&swept[1].1, node) - voltage(&swept[0].1, node);
        assert!(moved("b").abs() > 1e-3, "{setting}: {}", moved("b"));
    }
    let error = Engine::default()
        .run_dc_sweep(&parse(&deck), "REG:VRFE", 1.0, 2.0, 1.0)
        .expect_err("the part has no VRFE");
    assert!(error.to_string().contains("VRFE"), "{error}");
}

/// `.STEP MODEL` sets the card's value for each run, and a name the part does
/// not have is refused by that name.
#[test]
fn a_step_of_the_cards_value_moves_its_devices() {
    let stepped = |setting: &str| {
        let [deck, _] = card_and_lines(
            VALUES,
            &format!(".step model REG {setting} list 1.2 1.3\n.op\n"),
        );
        let netlist = parse(&deck);
        let steps = (netlist.analyses.iter())
            .filter_map(|analysis| match analysis {
                AnalysisCommand::Step(step) => Some(step.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        let engine = Engine::default();
        let limits = StepPlanLimits::new(4, 4, 4, 4);
        let plan = engine
            .plan_step_commands_with_abort(&netlist, &steps, limits, &NoAbort)
            .expect("two runs");
        let run = engine
            .materialize_step_run_with_abort(&plan, 1, &NoAbort)
            .expect("the second run");
        engine.run_dc_op(run.netlist())
    };
    let result = stepped("VREF").expect("the run solves");
    let [written, _] = card_and_lines(&values_with("VREF", 1.3), "");
    let written = operating_point(&written);
    assert_eq!(voltage(&result, "b"), voltage(&written, "b"));
    let error = stepped("VRFE").expect_err("the part has no VRFE");
    let expected = "Model REG sets VRFE, but RSPICE_FN_LINREG has no setting of that name";
    assert!(error.to_string().contains(expected), "{error}");
}

fn trials(deck: &str) -> MonteCarloResult {
    let study = MonteCarloRunConfig {
        first_trial: 0,
        num_runs: 6,
        seed: 1,
        distribution: Distribution::Gaussian { sigma: 0.01 },
        generic_spread: GenericSpread::default(),
        parameter_filter: None,
        environment: None,
        settled: None,
    };
    let result = Engine::default()
        .run_monte_carlo_voltages_with_abort(&parse(deck), &study, &NoAbort)
        .unwrap_or_else(|error| panic!("{deck}\n{error}"));
    assert_eq!(result.num_failures, 0, "{deck}");
    result
}

/// The spreads a card states move its devices, `LOT` all of them alike and
/// `DEV` each by itself, and so does a random value the card reads.
#[test]
fn a_study_varies_a_card_by_the_spreads_it_states() {
    // Both devices at their reference, with loads alike.
    let bench = "V1 in 0 12\nX1 in 0 a REG\nR1 a 0 100\nX2 in 0 b REG\nR2 b 0 100\n";
    let samples = |card: &str| {
        let result = trials(&format!("study\n{bench}{card}\n.end\n"));
        let of = |node: &str| result.variables[&format!("V({node})")].samples.clone();
        (of("A"), of("B"), result.variation_report())
    };
    let varies = |values: &[f64]| values.windows(2).any(|pair| pair[0] != pair[1]);

    let (a, b, report) = samples(".model REG RSPICE_FN_LINREG(TYPE=1 VREF=1.25 LOT=4%)");
    assert!(varies(&a));
    assert_eq!(a, b);
    assert!(a.iter().all(|value| (1.18..1.32).contains(value)), "{a:?}");
    assert_eq!(
        report,
        ["REG VREF: uniform, plus or minus 4 %, once for all devices of the model"]
    );

    let (a, b, report) = samples(".model REG RSPICE_FN_LINREG(TYPE=1 VREF=1.25 DEV 4%)");
    assert!(varies(&a) && varies(&b));
    assert!(a.iter().zip(&b).all(|(a, b)| a != b), "{a:?} {b:?}");
    assert_eq!(
        report,
        ["REG VREF: uniform, plus or minus 4 %, for each device"]
    );

    let (a, b, _) =
        samples(".param r=gauss(1,0.02,1)\n.model REG RSPICE_FN_LINREG(TYPE=1 VREF={1.25*r})");
    assert!(varies(&a));
    assert_eq!(a, b);
}

/// A card inside a subcircuit takes its spreads for each instance of it.
#[test]
fn a_card_in_a_subcircuit_varies_with_each_instance() {
    let deck = "cells\nV1 in 0 12\nXA in a cell WIDE=2\nR1 a 0 100\nXB in b cell WIDE=2\nR2 b 0 100\n\
                .subckt cell in out WIDE=1\nX1 in 0 out REG\n\
                .model REG RSPICE_FN_LINREG(TYPE=1 VREF=1.25 DEV={WIDE}%)\n.ends\n.end\n";
    let result = trials(deck);
    let of = |node: &str| &result.variables[&format!("V({node})")].samples;
    assert!(of("A").iter().zip(of("B")).all(|(a, b)| a != b));
    assert!(of("A").iter().all(|value| (1.21..1.29).contains(value)));
}
