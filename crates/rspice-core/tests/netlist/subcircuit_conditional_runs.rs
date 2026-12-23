//! What a run makes of the `.if` blocks a subcircuit's instances decide:
//! random values, the names of the nodes, and a run that is saved and
//! continued.
//!
//! A deck of the same circuits with each instance's cards written out has no
//! block to decide, and is what each deck here is compared with.

use std::path::Path;

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, MonteCarloStudyConfig, SimulationConfig};
use rspice_core::netlist::Netlist;
use rspice_core::solver::SimulationResult;

const INSTANCES: usize = 12;

/// [`INSTANCES`] instances of `cell`, 1 mA through each, with the cards
/// `cards` and `outputs`.
fn deck(cards: &str, outputs: &str) -> String {
    let mut text = String::from("random choices\n");
    for n in 1..=INSTANCES {
        text.push_str(&format!("X{n} n{n} 0 cell\nI{n} 0 n{n} 1m\n"));
    }
    text.push_str(cards);
    text.push_str(outputs);
    text.push_str(".end\n");
    text
}

fn solve(text: &str) -> SimulationResult {
    let netlist = Netlist::parse(text).unwrap_or_else(|error| panic!("{error}\n{text}"));
    Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| panic!("{error}\n{text}"))
}

fn voltage(result: &SimulationResult, node: &str) -> Option<f64> {
    let named = |name: &String| name.replace(':', ".").eq_ignore_ascii_case(node);
    let at = result.node_names.iter().position(named)?;
    Some(result.node_voltages[at])
}

/// The voltages at the top of the instances of `cards`, in volts, and across
/// the lower of the two resistors each has.
fn stacks(cards: &str) -> Vec<(f64, f64)> {
    let result = solve(&deck(cards, ".op\n"));
    (1..=INSTANCES)
        .map(|n| {
            let read = |node: String| {
                voltage(&result, &node)
                    .unwrap_or_else(|| panic!("{node} is missing from {:?}", result.node_names))
            };
            (read(format!("n{n}")), read(format!("x{n}.x")))
        })
        .collect()
}

fn assert_close(got: f64, expected: f64, what: &str) {
    assert!(
        (got - expected).abs() < 1e-6 * expected.abs(),
        "{what} is {got}, not {expected}"
    );
}

/// Both sides of each choice are taken, or the test shows nothing.
fn assert_both(chosen: impl Iterator<Item = bool>) {
    let taken = chosen.filter(|chosen| *chosen).count();
    assert!((1..INSTANCES).contains(&taken), "{taken} of {INSTANCES}");
}

const WRITTEN_OUT: &str = "\
.subckt cell p n
.param c={agauss(1k,100,1)}
.param t={agauss(1k,100,1)}
R1 p x {c}
R2 x n {t}
.ends
";

/// The branch redefines the first parameter and leaves the second, which the
/// condition read, as it was drawn.
#[test]
fn a_condition_and_the_circuit_read_one_draw() {
    let plain = stacks(WRITTEN_OUT);
    let chosen = stacks(
        "\
.subckt cell p n
.param c={agauss(1k,100,1)}
.param t={agauss(1k,100,1)}
.if (t>1k)
.param c={5k}
.endif
R1 p x {c}
R2 x n {t}
.ends
",
    );
    assert_both(plain.iter().map(|(_, t)| *t > 1.0));
    for (n, ((top, t), (got_top, got_t))) in plain.iter().zip(&chosen).enumerate() {
        let c = if *t > 1.0 { 5.0 } else { top - t };
        assert_close(*got_t, *t, &format!("the drawn resistance of X{}", n + 1));
        assert_close(got_top - got_t, c, &format!("the other one of X{}", n + 1));
    }
}

/// The condition makes the first draw of each instance and the branch it
/// takes the second.
#[test]
fn a_draw_in_a_branch_is_not_the_one_its_condition_made() {
    let plain = stacks(WRITTEN_OUT);
    let chosen = stacks(
        "\
.subckt cell p n
.if (agauss(1k,100,1)>1k)
.param t={agauss(1k,100,1)}
R1 p x 1k
.else
.param t={agauss(1k,100,1)}
R1 p x 2k
.endif
R2 x n {t}
.ends
",
    );
    assert_both(plain.iter().map(|(top, t)| top - t > 1.0));
    for (n, ((top, t), (got_top, got_t))) in plain.iter().zip(&chosen).enumerate() {
        let upper = if top - t > 1.0 { 1.0 } else { 2.0 };
        assert_close(*got_t, *t, &format!("the drawn resistance of X{}", n + 1));
        assert_close(got_top - got_t, upper, &format!("the branch of X{}", n + 1));
    }
}

/// A parameter that reads what a branch redefines follows it and keeps its
/// draw: with K=2, `t` is 1 kilohm more.
#[test]
fn a_value_worked_out_again_keeps_its_draw() {
    let plain = stacks(WRITTEN_OUT);
    let chosen = stacks(
        "\
.subckt cell p n
.param K=1
.param c={agauss(1k,100,1)}
.param t={K*1k-1k+agauss(1k,100,1)}
.param u={t+1}
.if (t>1k)
.param K=2
.endif
R1 p x {c}
R2 x n {u-1}
.ends
",
    );
    assert_both(plain.iter().map(|(_, t)| *t > 1.0));
    for (n, ((top, t), (got_top, got_t))) in plain.iter().zip(&chosen).enumerate() {
        let moved = if *t > 1.0 { t + 1.0 } else { *t };
        assert_close(
            *got_t,
            moved,
            &format!("the drawn resistance of X{}", n + 1),
        );
        assert_close(
            got_top - got_t,
            top - t,
            &format!("the other one of X{}", n + 1),
        );
    }
}

/// An output names a node that only the branch an instance takes has, which
/// follows a draw. The names are read with the draws the circuit is built
/// with, and asking for them moves none of those.
#[test]
fn a_node_of_a_randomly_chosen_branch_can_be_printed() {
    let cards = "\
.subckt cell p n
.param s={agauss(10,1,1)}
.if (s>10)
R1 p high 1k
R2 high n {s*100}
.else
R1 p low 1k
R2 low n {s*200}
.endif
.ends
";
    let unprinted = solve(&deck(cards, ".op\n"));
    let node = |result: &SimulationResult, n: usize| {
        ["high", "low"]
            .into_iter()
            .map(|name| format!("x{n}.{name}"))
            .find(|node| voltage(result, node).is_some())
            .expect("the instance has one of the nodes")
    };
    assert_both((1..=INSTANCES).map(|n| node(&unprinted, n).ends_with("high")));
    for n in 1..=INSTANCES {
        let node = node(&unprinted, n);
        let printed = solve(&deck(cards, &format!(".op\n.print op v({node})\n")));
        assert_eq!(
            voltage(&printed, &node),
            voltage(&unprinted, &node),
            "{node}"
        );
    }
}

/// The models of the inner subcircuit are declared in a branch and around it,
/// under several names.
const SAVED: &str = "\
saved and continued
V1 a 0 SIN(0 1 1k)
X1 a b outer mode={M}
R9 b 0 1k
C9 b 0 1u
.param M=1
.subckt outer p n mode=1
.model DX D(is=1e-14)
.model DY D(is=1e-14)
.model DZ D(is=1e-14)
.subckt inner p n m=1
.if (m==1)
.model DX D(is=1e-12)
.model DY D(is=1e-12)
.model DZ D(is=1e-12)
.endif
D1 p n DX
D2 p n DY
R1 p n 10k
.ends
X2 p n inner m={mode}
.ends
.tran 10u 2m
.end
";

/// The same deck, read again from other folders.
fn read_elsewhere() -> impl Iterator<Item = Netlist> {
    ["here", "there", "a/longer/way/off"]
        .into_iter()
        .map(|folder| {
            Netlist::parse_with_path(SAVED, &Path::new(folder).join("deck.cir"))
                .expect("the deck parses")
        })
}

#[test]
fn a_saved_transient_continues_when_the_deck_is_read_again_elsewhere() {
    let engine = Engine::new(SimulationConfig::default());
    let saved = Netlist::parse_with_path(SAVED, Path::new("deck.cir")).expect("the deck parses");
    let (_, end) = engine
        .run_tran_checkpointed_with_abort(&saved, 0.2e-3, 10e-6, &NoAbort)
        .expect("the first part runs");
    let checkpoint = end.into_checkpoint().expect("the run can be continued");
    for netlist in read_elsewhere() {
        engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, 0.3e-3, 10e-6, &NoAbort)
            .unwrap_or_else(|error| panic!("{:?}: {error}", netlist.source_path));
    }
}

#[test]
fn saved_monte_carlo_trials_are_those_of_the_deck_read_again_elsewhere() {
    let engine = Engine::new(SimulationConfig::default());
    let study = MonteCarloStudyConfig::new(4, 7, vec!["V(B)".to_owned()]);
    let started = |netlist: &Netlist| {
        engine
            .new_monte_carlo_checkpoint(netlist, &study, [1; 32], &NoAbort)
            .expect("the study starts")
    };
    let saved = Netlist::parse_with_path(SAVED, Path::new("deck.cir")).expect("the deck parses");
    let mut trials = started(&saved);
    for netlist in read_elsewhere() {
        trials
            .merge_with_limits(&started(&netlist), Default::default(), &NoAbort)
            .unwrap_or_else(|error| panic!("{:?}: {error}", netlist.source_path));
    }
}

/// A Touchstone file that is not there, named by a card or by an element.
#[test]
fn a_missing_data_file_is_refused_to_the_instance_that_takes_the_branch() {
    for cards in [
        ".model NN S file=\"nosuch.s2p\"\nS1 p n 0 NN\n",
        "S1 p n 0 NN file=\"nosuch.s2p\"\n.model NN S\n",
    ] {
        let read = |mode: u8| {
            let text = format!(
                "a missing file\nI1 0 a 1m\nX1 a 0 cell mode={mode}\n.subckt cell p n mode=1\n\
                 .if (mode==2)\n{cards}.else\nR1 p n 1k\n.endif\n.ends\n.op\n.end\n"
            );
            let folder = std::env::temp_dir().join("rspice-has-no-such-folder");
            Netlist::parse_with_path(&text, &folder.join("deck.cir"))
        };
        let netlist = read(1).unwrap_or_else(|error| panic!("{cards}: {error}"));
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{cards}: {error}"));
        assert_eq!(voltage(&result, "a"), Some(1.0), "{cards}");
        let error = read(2).expect_err("the file is missing").to_string();
        assert!(
            error.contains("instance 'X1'") && error.contains("nosuch.s2p") && !error.contains('@'),
            "{cards}: {error}"
        );
    }
}
