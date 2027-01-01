use super::*;
use rspice_simulation_contract::run_set::{Variation, VariesIn};

mod replay;

/// Two diodes on their own 1 mA sources share one model card, and a
/// resistor takes its value from a parameter the deck declares.
const DECK: &str = "mc trial\n\
I1 0 a 1m\n\
D1 a 0 dmod\n\
I2 0 b 1m\n\
D2 b 0 dmod\n\
.param rt=1k\n\
I3 0 c 1m\n\
R3 c 0 {rt}\n\
.model dmod d is=1e-14\n\
.end\n";

fn setup(variation: Variation) -> MonteCarloSetup {
    MonteCarloSetup {
        variation,
        parameters: vec![
            StatisticalParameter {
                id: "statistic-001".into(),
                parameter: "is".into(),
                model: Some("dmod".into()),
                file: "deck".into(),
                distribution: StatisticalDistribution::Gaussian,
                sigma: 10.0,
                percent: true,
                varies_in: VariesIn::ProcessAndMismatch,
            },
            StatisticalParameter {
                id: "statistic-002".into(),
                parameter: "rt".into(),
                model: None,
                file: "deck".into(),
                distribution: StatisticalDistribution::Uniform,
                sigma: 5.0,
                percent: true,
                varies_in: VariesIn::Process,
            },
        ],
        ..MonteCarloSetup::default()
    }
}

/// V(a), V(b) and V(c) of the deck with `lines` before its `.end`.
fn solve(lines: Option<String>) -> [f64; 3] {
    let deck = match lines {
        Some(lines) => DECK.replace(".end\n", &format!("{lines}\n.end\n")),
        None => DECK.to_owned(),
    };
    let netlist = rspice_core::Netlist::parse(&deck).expect("the trial deck parses");
    let result = rspice_core::Engine::default()
        .resolved_for_netlist(&netlist)
        .run_dc_op(&netlist)
        .expect("the trial solves");
    ["a", "b", "c"].map(|node| {
        let index = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .expect("the node");
        result.node_voltages[index]
    })
}

fn trial(setup: &MonteCarloSetup, number: u64) -> [f64; 3] {
    solve(Some(trial_lines(setup, number).expect("the trial's lines")))
}

/// Trials differ by a row the setup draws, or by a spread the circuit writes
/// that a device uses; a Monte Carlo with neither is one trial run again.
#[test]
fn monte_carlo_trials_vary_by_a_drawn_row_or_a_written_spread() {
    let nothing = |setup: &MonteCarloSetup, deck: &str| {
        let netlist = rspice_core::Netlist::parse(deck).expect("the deck parses");
        super::nothing_varies(
            setup,
            &netlist,
            rspice_core::ResourceLimits::default(),
            &rspice_core::NoAbort,
        )
        .expect("the deck's spreads read")
    };
    let varies = |setup: &MonteCarloSetup, deck: &str| nothing(setup, deck).is_none();
    assert!(varies(&setup(Variation::Both), DECK));
    let none = MonteCarloSetup {
        parameters: Vec::new(),
        ..setup(Variation::Both)
    };
    assert!(!varies(&none, DECK));
    // A row that varies in process alone is not drawn by trials of mismatch.
    let mut process = setup(Variation::Mismatch);
    process
        .parameters
        .retain(|row| row.varies_in == VariesIn::Process);
    assert!(!process.parameters.is_empty());
    assert!(!varies(&process, DECK));
    for (plain, spread) in [
        ("R3 c 0 {rt}", "R3 c 0 {agauss(1k,50,3)}"),
        ("d is=1e-14", "d is=1e-14 dev=5%"),
        (".param rt=1k", ".param rt=1k\n.tolerance rt 0.05 uniform"),
    ] {
        let deck = DECK.replace(plain, spread);
        assert_ne!(deck, DECK);
        assert!(varies(&none, &deck), "{spread}");
    }
    // A part's tolerance is drawn with the mismatch, never by trials of
    // process alone; the same trials draw a random value.
    let of_process = MonteCarloSetup {
        parameters: Vec::new(),
        ..setup(Variation::Process)
    };
    assert_eq!(nothing(&of_process, DECK), Some(NOTHING_VARIES[0]));
    let part = DECK.replace(".param rt=1k", ".param rt=1k\n.tolerance rt 0.05 uniform");
    assert_eq!(nothing(&of_process, &part), Some(NOTHING_VARIES[1]));
    let both = part.replace("d is=1e-14", "d is={agauss(1e-14,1e-15,3)}");
    assert_ne!(both, part);
    assert_eq!(nothing(&of_process, &both), None);
    // A spread no device uses changes no trial.
    let unused = DECK.replace(".param rt=1k", ".param rt=1k other={agauss(1,0.1,3)}");
    assert!(!varies(&none, &unused));
}

/// A trial that keeps its parameters names what it drew, model card rows by
/// their parameter and card; one that does not says nothing.
#[test]
fn monte_carlo_a_trial_keeps_its_parameters_only_where_asked() {
    let drawn = std::collections::BTreeMap::from([
        ("rspice_mc_1".to_owned(), 0.021),
        ("rt".to_owned(), 1012.5),
    ]);
    for keep in [false, true] {
        let asked = MonteCarloSetup {
            save_parameters: keep,
            ..setup(Variation::Process)
        };
        let lines = trial_lines(&asked, 2).expect("the trial's lines");
        let deck = DECK.replace(".end\n", &format!("{lines}\n.end\n"));
        let netlist = rspice_core::Netlist::parse(&deck).expect("the trial deck parses");
        let line = netlist.spectre_statistics.trial_draws_line(&drawn);
        if keep {
            assert_eq!(
                line.as_deref(),
                Some("Trial 2 drew is (dmod) +2.1000%, rt 1.0125e3")
            );
        } else {
            assert_eq!(line, None);
        }
    }
}

#[test]
fn monte_carlo_a_trial_deck_draws_the_rows_and_replays_exactly() {
    let both = setup(Variation::Both);
    let nominal = solve(None);
    assert_eq!(nominal[0], nominal[1], "one card, one nominal");
    assert!((nominal[2] - 1.0).abs() < 1e-9, "1 mA through 1 kOhm");

    let first = trial(&both, 1);
    assert_eq!(first, trial(&both, 1), "a trial replays to the bit");
    assert_ne!(first, trial(&both, 2), "trials differ");
    assert_ne!(first[0], first[1], "each diode draws its own mismatch");
    assert!(
        (first[2] - 1.0).abs() > 1e-6,
        "the declared parameter varies"
    );
    assert!(
        (first[2] - 1.0).abs() <= 0.05 * 3.0_f64.sqrt() + 1e-12,
        "a uniform 5 % sigma stays inside its range"
    );

    // Another seed draws other trials.
    let reseeded = MonteCarloSetup {
        seed: 7,
        ..both.clone()
    };
    assert_ne!(first, trial(&reseeded, 1));
}

#[test]
fn monte_carlo_the_variation_choice_reaches_each_trial() {
    let process = trial(&setup(Variation::Process), 3);
    assert_eq!(
        process[0], process[1],
        "process alone moves both diodes together"
    );
    let nominal = solve(None);
    assert_ne!(process[0], nominal[0]);

    let mismatch = trial(&setup(Variation::Mismatch), 3);
    assert_ne!(mismatch[0], mismatch[1], "mismatch moves each diode apart");
    assert!(
        (mismatch[2] - nominal[2]).abs() < 1e-12,
        "a process-only parameter stays nominal in a mismatch run"
    );
}

#[test]
fn monte_carlo_a_trial_draws_the_deck_s_random_functions_where_process_varies() {
    let deck = DECK.replace(".param rt=1k", ".param rt={agauss(1k, 100, 1)}");
    let at = |lines: Option<String>| {
        let deck = match lines {
            Some(lines) => deck.replace(".end\n", &format!("{lines}\n.end\n")),
            None => deck.clone(),
        };
        let netlist = rspice_core::Netlist::parse(&deck).expect("the deck parses");
        let result = rspice_core::Engine::default()
            .resolved_for_netlist(&netlist)
            .run_dc_op(&netlist)
            .expect("the deck solves");
        let index = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("c"))
            .expect("node c");
        result.node_voltages[index]
    };
    let nominal = at(Some(NOMINAL_LINES.to_owned()));
    assert!(
        (nominal - 1.0).abs() < 1e-9,
        "agauss reads its nominal: {nominal}"
    );
    let process = MonteCarloSetup {
        parameters: Vec::new(),
        ..setup(Variation::Process)
    };
    let first = at(Some(trial_lines(&process, 1).expect("lines")));
    assert!((first - 1.0).abs() > 1e-6, "the trial draws agauss");
    assert_eq!(first, at(Some(trial_lines(&process, 1).expect("lines"))));
    assert_ne!(first, at(Some(trial_lines(&process, 2).expect("lines"))));
    let mismatch = MonteCarloSetup {
        parameters: Vec::new(),
        ..setup(Variation::Mismatch)
    };
    let held = at(Some(trial_lines(&mismatch, 1).expect("lines")));
    assert!(
        (held - 1.0).abs() < 1e-9,
        "a mismatch run leaves it nominal"
    );
}

#[test]
fn monte_carlo_a_model_file_s_statistics_blocks_read_as_rows() {
    let source = "simulator lang=spectre\n\
parameters vth_n=0.4 tox=4n\n\
statistics {\n\
  process {\n\
    vary tox dist=gauss std=2 percent=yes\n\
    vary vth_n dist=gauss std=0.01\n\
  }\n\
  mismatch {\n\
    vary vth_n dist=gauss std=0.002\n\
  }\n\
}\n";
    let rows = file_statistics(std::path::Path::new("models.scs"), source).expect("the file reads");
    let summary: Vec<(&str, &str, &str, bool, VariesIn)> = rows
        .iter()
        .map(|row| {
            (
                row.parameter.as_str(),
                row.distribution,
                row.spread.as_str(),
                row.percent,
                row.varies_in,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("tox", "Gaussian", "2", true, VariesIn::Process),
            (
                "vth_n",
                "Gaussian",
                "0.01",
                false,
                VariesIn::ProcessAndMismatch
            ),
        ]
    );
}

#[test]
fn monte_carlo_a_row_naming_no_card_is_refused_with_its_name() {
    let mut wrong = setup(Variation::Both);
    wrong.parameters[0].model = Some("nomodel".into());
    let lines = trial_lines(&wrong, 1).expect("lines");
    let deck = DECK.replace(".end\n", &format!("{lines}\n.end\n"));
    let refusal = rspice_core::Netlist::parse(&deck).expect_err("no such card");
    assert!(refusal.to_string().contains("is of nomodel"), "{refusal}");
}

/// A trial is drawn by its number alone, so it draws the same values at
/// every temperature its deck is solved at: the resistor it varies, which
/// has no temperature coefficient, reads the same at 27 and 125 degrees, in
/// every variation the run draws.
#[test]
fn monte_carlo_a_trial_draws_the_same_values_at_every_temperature() {
    let nominal = solve(None)[2];
    for variation in Variation::ALL {
        let mut drawn = setup(variation);
        drawn.parameters[1].varies_in = VariesIn::ProcessAndMismatch;
        let lines = trial_lines(&drawn, 4).expect("the trial's lines");
        let typical = solve(Some(lines.clone()))[2];
        let hot = solve(Some(format!(".temp 125\n{lines}")))[2];
        assert_ne!(typical, nominal, "{variation:?} draws the resistor");
        assert_eq!(
            typical, hot,
            "{variation:?} draws alike at both temperatures"
        );
    }
}

/// A trial draws by its number alone, but its expressions are solved at the
/// deck's own temperature: a resistor whose value scales the drawn parameter
/// by temperature reads 1.98 times its 27-degree value at 125 degrees.
#[test]
fn monte_carlo_a_trial_solves_its_expressions_at_the_deck_temperature() {
    let deck = DECK.replace("R3 c 0 {rt}", "R3 c 0 {rt*(1+0.01*(temper-27))}");
    let solve_c = |extra: &str| {
        let deck = deck.replace(".end\n", &format!("{extra}\n.end\n"));
        let netlist = rspice_core::Netlist::parse(&deck).expect("the trial deck parses");
        let result = rspice_core::Engine::default()
            .resolved_for_netlist(&netlist)
            .run_dc_op(&netlist)
            .expect("the trial solves");
        let index = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("c"))
            .expect("the node");
        result.node_voltages[index]
    };
    let nominal_typical = solve_c("");
    let nominal_hot = solve_c(".temp 125");
    let lines = trial_lines(&setup(Variation::Process), 4).expect("the trial's lines");
    let typical = solve_c(&lines);
    let hot = solve_c(&format!(".temp 125\n{lines}"));
    assert!(
        (nominal_hot / nominal_typical - 1.98).abs() < 1e-9,
        "the nominal deck scales"
    );
    assert!(
        (hot / typical - 1.98).abs() < 1e-9,
        "the trial scales by the deck's temperature"
    );
}
