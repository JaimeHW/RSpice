//! The decks of a run set's points: read once for each choice of model
//! sections, and right in every card a row sets.

use super::super::point_decks::read;
use super::*;
use crate::sweeps::CornerRunConfig;
use rspice_model_library::CornerModelBinding;
use std::sync::atomic::{AtomicUsize, Ordering};

fn reads(section: &str) -> ModelSections {
    ModelSections::chosen().with("kit.lib", &[section.to_owned()])
}

/// A contract of the sections `cards` names, each with the cards it brings.
fn contract(cards: &[(&str, &str)], supplies: &[String]) -> Arc<CornerContract> {
    Arc::new(CornerContract::new(CornerRunConfig {
        section_sets: cards.iter().map(|(section, _)| reads(section)).collect(),
        supply_source_names: supplies.to_vec(),
        model_bindings: cards
            .iter()
            .map(|(section, cards)| CornerModelBinding {
                sections: reads(section),
                source_label: format!("kit.lib [{section}]"),
                section: Some((*section).to_owned()),
                materialized_model_cards: (*cards).to_owned(),
            })
            .collect(),
        ..Default::default()
    }))
}

/// The decks of `points`, and how many decks were read for them.
fn decks_of(
    deck: &str,
    points: &[PreparedPvtPoint],
) -> (Result<PointDecks, PreparationError>, usize) {
    let limits = rspice_core::ResourceLimits::default();
    let readings = AtomicUsize::new(0);
    let decks = PointDecks::of(
        &TaskDeck::whole(deck),
        points,
        &Default::default(),
        &|deck| {
            readings.fetch_add(1, Ordering::Relaxed);
            read(deck, limits, &rspice_core::NoAbort)
        },
        2,
        &rspice_core::NoAbort,
    );
    (decks, readings.into_inner())
}

/// A run of many supply voltages, source values and trials reads its deck
/// once for each choice of model sections. Every point's deck shares that
/// choice's text and holds its own values and its own trial.
#[test]
fn a_runs_points_read_the_deck_once_for_each_choice_of_model_sections() {
    let supplies = ["VDD".to_owned()];
    let contract = contract(
        &[("TT", ".param rload=1k"), ("FF", ".param rload=500")],
        &supplies,
    );
    let deck = "kit\nVDD vdd 0 DC 1.8 AC 1\nIB vdd out 1m\nR1 out 0 {rload}\n.op\n.end\n";
    let mut points = Vec::new();
    for section in ["TT", "FF"] {
        for listed in [1.62, 1.98] {
            for bias in ["1m", "2m"] {
                for trial in 0..5 {
                    let mut point = reference_pvt_point(27.0);
                    point.sections = reads(section);
                    point.corner_contract = Some(Arc::clone(&contract));
                    point.voltage = Some(listed);
                    point.supply_source_names = supplies.to_vec();
                    point.source_overrides = vec![("ib".to_owned(), bias.to_owned())];
                    point.parameter_overrides = vec![("w".to_owned(), "2u".to_owned())];
                    point.run_set_point_key = Some(points.len().to_string());
                    point.monte_carlo = Some((None, format!(".options seed={trial}\n")));
                    points.push(point);
                }
            }
        }
    }
    let (decks, readings) = decks_of(deck, &points);
    let decks = decks.expect("the points have their decks");
    assert_eq!(readings, 2, "one reading for each choice of sections");

    let first = |index: usize| decks.point(index).deck.as_ref().expect("a deck of its own");
    for (index, point) in points.iter().enumerate() {
        let made = decks.point(index);
        let own = first(index);
        assert!(own.shares_text_with(first(index / 20 * 20)));
        assert_eq!(made.nominal_supply_voltage, Some(1.8));
        let mut own = own.clone();
        decks
            .write_environment(
                index,
                &mut own,
                &crate::runner::AnalysisExecutionEnvironment {
                    temperature_celsius: 27.0,
                    supply_voltage: point.voltage,
                    nominal_supply_voltage: made.nominal_supply_voltage,
                    supply_source_names: supplies.to_vec(),
                },
            )
            .expect("the supply is written");
        let text = own.text();
        let bias = &point.source_overrides[0].1;
        let trial = &point.monte_carlo.as_ref().unwrap().1;
        let resistance = if index < 20 { "1k" } else { "500" };
        for card in [
            format!("IB vdd out {bias}\n"),
            format!(".param rload={resistance}\n"),
            format!(".param w=2u\n{trial}.OPTIONS TEMP=27\n.end\n"),
        ] {
            assert!(text.contains(&card), "{card}{text}");
        }
        let parsed = rspice_core::Netlist::parse(&text).expect("parses");
        let nominal = crate::netlist_preparation::infer_nominal_supply_voltage(
            &parsed,
            &supplies,
            &rspice_core::NoAbort,
        )
        .expect("has its supply");
        assert!((nominal - point.voltage.unwrap()).abs() < 1e-12, "{text}");
    }
}

/// A source that only some choices of sections bring is refused for the
/// choice that lacks it.
#[test]
fn a_source_one_choice_of_sections_lacks_is_refused() {
    let contract = contract(
        &[("TT", "VBIAS b 0 1\nRB b 0 1k"), ("FF", "RB b 0 1k")],
        &[],
    );
    let point = |section: &str| {
        let mut point = reference_pvt_point(27.0);
        point.sections = reads(section);
        point.corner_contract = Some(Arc::clone(&contract));
        point.source_overrides = vec![("VBIAS".to_owned(), "2".to_owned())];
        point
    };
    let deck = "kit\nR1 b 0 1k\n.op\n.end\n";
    let (decks, readings) = decks_of(deck, &[point("TT"), point("TT")]);
    assert_eq!(readings, 1);
    let decks = decks.expect("TT has the source");
    assert!(
        decks
            .point(1)
            .deck
            .as_ref()
            .is_some_and(|deck| deck.text().contains("VBIAS b 0 2\n"))
    );
    let refusal = decks_of(deck, &[point("TT"), point("FF")]).0.err();
    assert_eq!(
        refusal.expect("FF lacks it").message(),
        "Source \"VBIAS\" is not in the deck"
    );
}

/// A supply row sets the first supply it names to exactly the voltage it
/// lists, and the others keep their ratio to it. The two ways a run takes a
/// point's supply agree: scaled in the parsed deck, and written into the
/// deck's text.
#[test]
fn a_supply_row_sets_its_sources_to_the_voltage_it_lists() {
    let prepare = |supplies: &[&str], listed: f64| {
        let names: Vec<String> = (0..supplies.len()).map(|at| format!("VS{at}")).collect();
        let sources = supplies
            .iter()
            .enumerate()
            .map(|(at, value)| format!("VS{at} n{at} 0 {value}\nR{at} n{at} 0 1k\n"))
            .collect::<String>();
        let deck = format!("supplies\n.param rail=2.5\n{sources}.op\n.end\n");
        let mut point = reference_pvt_point(27.0);
        point.voltage = Some(listed);
        point.supply_source_names = names.clone();
        point.parameter_overrides = vec![("rail".to_owned(), "3".to_owned())];
        point.corner_contract = Some(Arc::new(CornerContract::new(CornerRunConfig {
            section_sets: vec![ModelSections::chosen()],
            voltages: vec![listed],
            supply_source_names: names.clone(),
            ..Default::default()
        })));
        decks_of(&deck, &[point]).0.map(|decks| (decks, names))
    };
    let solve = |netlist: &rspice_core::Netlist, count: usize| -> Vec<f64> {
        let point = rspice_core::Engine::default()
            .run_dc_op(netlist)
            .expect("solves");
        (0..count)
            .map(|at| point.try_voltage_named(&format!("n{at}")).expect("a node"))
            .collect()
    };
    for (supplies, listed, expected) in [
        (&["DC 5"][..], 3.3, &[3.3][..]),
        (&["5"], 3.3, &[3.3]),
        (&["dc=5 AC 1"], 3.3, &[3.3]),
        (&["AC 1 DC = 5"], 3.3, &[3.3]),
        (&["DC {2 * rail}"], 3.3, &[3.3]),
        (&["'2*rail' AC 1"], 3.3, &[3.3]),
        (&["rail"], 3.3, &[3.3]),
        (&["DC 15", "DC -15"], 12.0, &[12.0, -12.0]),
        (&["DC 2.5", "DC 5"], 4.0, &[4.0, 8.0]),
        (&["DC -5", "DC 10"], 4.0, &[-4.0, 8.0]),
        (&["DC {rail}", "DC 6"], 4.0, &[4.0, 8.0]),
        (&["AC 1\n+ DC 5"], 3.3, &[3.3]),
        (
            &["AC 1 ; DC 9\n\n* DC 8\n+DC\n  + = {2 *\n+ rail} $ DC 7"],
            3.3,
            &[3.3],
        ),
    ] {
        let (decks, names) = prepare(supplies, listed).expect("prepares");
        let own = decks.point(0);
        let nominal = own.nominal_supply_voltage.expect("a nominal");
        let mut deck = own.deck.clone().expect("a deck of its own");
        let mut scaled = rspice_core::Netlist::parse(&deck.text()).expect("parses");
        crate::netlist_preparation::apply_voltage_corner(
            &mut scaled,
            listed,
            nominal,
            &names,
            &rspice_core::NoAbort,
        )
        .expect("scales");
        decks
            .write_environment(
                0,
                &mut deck,
                &crate::runner::AnalysisExecutionEnvironment {
                    temperature_celsius: 27.0,
                    supply_voltage: Some(listed),
                    nominal_supply_voltage: Some(nominal),
                    supply_source_names: names,
                },
            )
            .expect("writes the supplies");
        let written = rspice_core::Netlist::parse(&deck.text())
            .unwrap_or_else(|error| panic!("{error}\n{}", deck.text()));
        for netlist in [&scaled, &written] {
            let solved = solve(netlist, supplies.len());
            assert!(
                solved
                    .iter()
                    .zip(expected)
                    .all(|(solved, expected)| (solved - expected).abs() < 1e-9),
                "{supplies:?} at {listed} V: {solved:?}\n{}",
                deck.text()
            );
        }
    }
    // A source row of the point may set the supply too, to an expression of
    // the parameters the point sets: the supply is scaled from what that makes.
    let supplies = ["VDD".to_owned()];
    let mut point = reference_pvt_point(27.0);
    point.voltage = Some(3.3);
    point.supply_source_names = supplies.to_vec();
    point.source_overrides = vec![("VDD".to_owned(), "{2*rail}".to_owned())];
    point.parameter_overrides = vec![("rail".to_owned(), "3".to_owned())];
    point.corner_contract = Some(contract(&[("TT", ".param used=1")], &supplies));
    point.sections = reads("TT");
    let deck = "set twice\n.param rail=2.5\nVDD a 0 AC 1\n+ DC 1\nR1 a 0 1k\n.op\n.end\n";
    let (decks, _) = decks_of(deck, &[point]);
    let nominal = decks.expect("prepares").point(0).nominal_supply_voltage;
    assert_eq!(nominal, Some(6.0));

    let refusal = prepare(&["DC 0"], 3.3).err().expect("0 V has no scale");
    assert!(
        refusal
            .to_string()
            .contains("The supply VS0 is 0 V in the design"),
        "{refusal}"
    );
}

/// Stop ends the work on the points' decks.
#[test]
fn stopping_a_run_ends_the_reading_of_its_points() {
    let mut point = reference_pvt_point(27.0);
    point.source_overrides = vec![("V1".to_owned(), "2".to_owned())];
    let refusal = PointDecks::of(
        &TaskDeck::whole("stopped\nV1 a 0 1\nR1 a 0 1k\n.op\n.end\n"),
        &[point],
        &Default::default(),
        &|_| panic!("nothing is read once the run is stopped"),
        2,
        &rspice_core::abort_signal::ImmediateAbort,
    )
    .err()
    .expect("the run is stopped");
    assert!(refusal.is_aborted(), "{refusal}");
}

/// A saved output of a cell's port reads the net the port is on. The points
/// of a run that differ by a value have the same nets, and are bound by one
/// reading of the deck; a deck whose cards depend on the value is read at
/// each point, so the output reads the net the port is on at that point.
#[test]
fn an_output_of_a_port_reads_the_net_it_is_on_at_each_point() {
    use crate::output_contract::SourceCandidate;
    use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};

    let nets = |placed: &str| {
        let mut run = parts();
        run.executable_netlist = format!(
            "a port\n.param MODE=0\n.subckt cell out\nR1 out 0 1k\n.ends cell\n\
             V1 first 0 1\nV2 second 0 2\n{placed}.op\n.end\n"
        );
        let output = SavedOutput::new(
            "port",
            "V(X1.out)",
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("a valid output");
        let mut op = prepared("op", "DC Operating Point", task());
        let contract = PreparedSavedOutput::prepare(&output, op.instance_id, &op.task.spec)
            .expect("the output prepares")
            .expect("it applies to an operating point");
        op = op.with_saved_output_contracts(vec![contract]);
        run.tasks = vec![op];
        run.run_set = Some(global_parameter_run_set("MODE", &["0", "1"]));
        let snapshot = PreparedRunSnapshot::new(run).expect("both points prepare");
        snapshot
            .tasks
            .iter()
            .map(|task| {
                let candidates = task.saved_output_contracts[0].source_candidates("v(x1.out)");
                ["V(FIRST)", "V(SECOND)"].map(|net| {
                    candidates.iter().any(|candidate| {
                        matches!(candidate, SourceCandidate::Probe(probe)
                            if probe.eq_ignore_ascii_case(net))
                    })
                })
            })
            .collect::<Vec<_>>()
    };
    let (first, second) = ([true, false], [false, true]);
    assert_eq!(nets("X1 first cell\n"), [first, first]);
    assert_eq!(
        nets(".if (MODE == 1)\nX1 second cell\n.else\nX1 first cell\n.endif\n"),
        [first, second]
    );
}

/// A deck that stops reading once a row's value is in it stops the run on
/// that row, not on the outputs, which are read from it.
#[test]
fn a_value_that_breaks_the_deck_is_refused_on_its_row() {
    use crate::preparation::PreparationSubject;
    use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};

    let mut run = parts();
    run.executable_netlist = "a load\n.param MODE=0\nV1 first 0 1\nR1 first 0 1k\n\
         .if (MODE == 1)\nR2 first\n.endif\n.op\n.end\n"
        .to_owned();
    let output = SavedOutput::new(
        "first",
        "V(first)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a valid output");
    let mut op = prepared("op", "DC Operating Point", task());
    let contract = PreparedSavedOutput::prepare(&output, op.instance_id, &op.task.spec)
        .expect("the output prepares")
        .expect("it applies to an operating point");
    op = op.with_saved_output_contracts(vec![contract]);
    run.tasks = vec![op];
    let run_set = global_parameter_run_set("MODE", &["0", "1"]);
    let row = run_set
        .state
        .enabled_dimensions()
        .next()
        .expect("the run set has its row")
        .clone();
    run.run_set = Some(run_set);

    let error = PreparedRunSnapshot::new(run).expect_err("the second point's deck does not read");
    assert_eq!(
        error.subject(),
        Some(&PreparationSubject::RunSet {
            dimension_id: Some(row.id.clone()),
        })
    );
    assert!(
        error.message().starts_with("MODE = 1 cannot run: "),
        "{}",
        error.message()
    );
}
