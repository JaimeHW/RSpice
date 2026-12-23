//! `.if` blocks in a subcircuit whose conditions read what an instance sets.
//!
//! Each instance has the cards it would have with its own values written in
//! the body. Every fixture passes 1 mA through its instances, so an instance
//! reads its resistance in kilohms as volts, and each value is the resistance
//! of the branch the instance's own values pick.
//!
//! Xyce refuses `.if` inside a subcircuit, and QSPICE and ngspice disagree
//! where a branch holds more than elements, so the values are worked out by
//! hand where a test says so.

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::{Netlist, UnreadSourceReason};

/// One instance of `rr` for each of `settings`, 1 mA through each, and the
/// definitions `cards`.
fn deck(settings: &[&str], cards: &str) -> String {
    let mut text = String::from("instances with a choice\n");
    for (index, setting) in settings.iter().enumerate() {
        let n = index + 1;
        text.push_str(&format!("X{n} n{n} 0 rr {setting}\nI{n} 0 n{n} 1m\n"));
    }
    text.push_str(cards);
    text.push_str(".op\n.end\n");
    text
}

fn voltage(result: &rspice_core::solver::SimulationResult, node: &str) -> f64 {
    let at = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("{node} is missing from {:?}", result.node_names));
    result.node_voltages[at]
}

fn solve(netlist: &Netlist) -> rspice_core::solver::SimulationResult {
    Engine::new(SimulationConfig::default())
        .run_dc_op(netlist)
        .expect("the operating point solves")
}

/// Each instance of [`deck`] has `kilohms`.
fn assert_resistances(settings: &[&str], cards: &str, kilohms: &[f64]) {
    let netlist = Netlist::parse(&deck(settings, cards)).expect("the deck parses");
    let result = solve(&netlist);
    for (index, (setting, expected)) in settings.iter().zip(kilohms).enumerate() {
        let got = voltage(&result, &format!("n{}", index + 1));
        assert!(
            (got - expected).abs() < 1e-6 * expected,
            "`{setting}` has {got} kilohms, not {expected}"
        );
    }
}

fn refusal(settings: &[&str], cards: &str) -> String {
    let refused = Netlist::parse(&deck(settings, cards)).and_then(|netlist| {
        Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .map(|_| ())
            .map_err(|error| rspice_core::netlist::ParseError::InvalidValue(error.to_string()))
    });
    refused.expect_err("the deck is refused").to_string()
}

/// ngspice-46 and QSPICE both give 1 and 2; the third instance has the
/// default.
#[test]
fn each_instance_takes_the_branch_its_own_value_picks() {
    assert_resistances(
        &["MODE=1", "MODE=2", ""],
        "\
.subckt rr p n MODE=1
.if (MODE==2)
R1 p n 2k
.else
R1 p n 1k
.endif
.ends
",
        &[1.0, 2.0, 1.0],
    );
}

/// By hand, and as ngspice-46 gives for the first three.
#[test]
fn a_value_passed_down_two_levels_picks_among_elseif_branches() {
    assert_resistances(
        &["M=1", "M=2", "M=3", "M=4"],
        "\
.subckt rr p n M=1
Xi p n leaf MODE={M}
.ends
.subckt leaf p n MODE=1
.if (MODE==2)
R1 p n 2k
.elseif (MODE==3)
R1 p n 3k
.elseif (MODE>3)
R1 p n 4k
.else
R1 p n 1k
.endif
.ends
",
        &[1.0, 2.0, 3.0, 4.0],
    );
}

/// By hand: A=1 leaves the 1k resistor alone; A=2, B=1 is 1k with 1k in
/// parallel, 0.5k; A=2, B=2 is 1k with 3k in parallel, 0.75k.
#[test]
fn a_block_inside_a_branch_is_decided_for_the_instances_that_reach_it() {
    assert_resistances(
        &["A=1 B=2", "A=2 B=1", "A=2 B=2"],
        "\
.subckt rr p n A=1 B=1
R0 p n 1k
.if (A==2)
.if (B==2)
R1 p n 3k
.else
R1 p n 1k
.endif
.endif
.ends
",
        &[1.0, 0.5, 0.75],
    );
}

/// By hand: K is 10 or 20 for MODE 1 or 2, so RV is 1k or 2k. ngspice-46
/// gives 1 and 1, QSPICE 2 and 2: neither follows the second instance's K.
#[test]
fn a_body_parameter_before_the_condition_follows_the_instance() {
    assert_resistances(
        &["MODE=1", "MODE=2"],
        "\
.subckt rr p n MODE=1
.param K={MODE*10}
.if (K==20)
.param RV=2k
.else
.param RV=1k
.endif
R1 p n {RV}
.ends
",
        &[1.0, 2.0],
    );
}

/// By hand: a default of the `.subckt` line reads what the instance's own
/// branch sets, a number or an expression, and the deck's values without
/// one. ngspice-46 and QSPICE give the first instance's 6 to both.
#[test]
fn a_default_reads_what_the_instances_own_branch_sets() {
    for branch in [
        ".param tox={c*2} dl=2\n",
        ".param tox={c*3}\n",
        ".param tox=6\n",
    ] {
        assert_resistances(
            &["MODE=1", "MODE=2"],
            &format!(
                "\
.param tox=2 dl=0 c=2
.subckt rr p n MODE=1 RV={{(tox+dl)*1k}}
.if (MODE==1)
{branch}.endif
R1 p n {{RV}}
.ends
"
            ),
            &[6.0, 2.0],
        );
    }
}

/// As ngspice-46 and QSPICE give: a default reads what the body sets in a
/// cell without a block too, and in one whose block the deck decides.
#[test]
fn a_default_reads_what_the_body_sets() {
    for (deck_values, body) in [
        (".param tox=2 dl=0 c=2\n", ".param tox={c*2} dl=2\n"),
        (".param c=2 dl=0\n", ".param tox={c*3}\n"),
        (
            ".param tox=2 dl=0 c=2\n",
            ".if (MODE==1)\n.param tox={c*2} dl=2\n.endif\n",
        ),
    ] {
        assert_resistances(
            &[""],
            &format!(
                "{deck_values}.subckt rr p n MODE=1 RV={{(tox+dl)*1k}}\n{body}R1 p n {{RV}}\n.ends\n"
            ),
            &[6.0],
        );
    }
}

/// By hand: f(1k) is 1k or 2k. ngspice-46 gives 1 and 1, QSPICE 2 and 2.
#[test]
fn a_function_the_branches_define_is_the_instances_own() {
    assert_resistances(
        &["MODE=1", "MODE=2"],
        "\
.subckt rr p n MODE=1
.if (MODE==2)
.func f(x) {2*x}
.else
.func f(x) {x}
.endif
R1 p n {f(1k)}
.ends
",
        &[1.0, 2.0],
    );
}

/// By hand: f(1) is 1 or 2, and each card reads it in its own way. ngspice-46
/// takes the last definition of f whatever the condition says, QSPICE the
/// first.
#[test]
fn cards_after_the_block_call_the_function_of_the_instances_own_branch() {
    for cards in [
        ".param RV={f(SIZE)*1k}\nR1 p n {RV}\n",
        ".func g(x) {f(x)*1k}\n.param RV={g(SIZE)}\nR1 p n {RV}\n",
        ".if (SIZE==1)\n.param RV={f(1)*1k}\n.else\n.param RV=7k\n.endif\nR1 p n {RV}\n",
        ".subckt part a b RV={f(1)*1k}\nR1 a b {RV}\n.ends\nX1 p n part\n",
    ] {
        let block = "\
.subckt rr p n MODE=1 SIZE=1
.func f(x) {x}
.if (MODE==2)
.func f(x) {2*x}
.endif
";
        assert_resistances(
            &["MODE=1", "MODE=2"],
            &format!("{block}{cards}.ends\n"),
            &[1.0, 2.0],
        );
    }
    assert_starting_voltages(
        "\
.if (MODE==2)
.func f(x) {2*x}
.else
.func f(x) {x}
.endif
.ic v(m)={f(1)}
",
        [1.0, 2.0],
    );
}

/// The instance whose branch leaves a function undefined is told so.
#[test]
fn a_function_the_taken_branch_does_not_define_is_named() {
    let error = refusal(
        &["MODE=2", "MODE=1"],
        "\
.subckt rr p n MODE=1
.if (MODE==2)
.func f(x) {2*x}
.endif
.param RV={f(1k)}
R1 p n {RV}
.ends
",
    );
    assert!(
        error.contains("instance X2: ") && error.contains("Unknown function: F"),
        "{error}"
    );
}

/// By hand, and as ngspice-46 gives: one square of 1k or 2k sheet.
#[test]
fn a_model_name_two_branches_define_is_the_taken_branchs_card() {
    assert_resistances(
        &["MODE=1", "MODE=2"],
        "\
.subckt rr p n MODE=1
.if (MODE==2)
.model rmod r rsh=2k
.else
.model rmod r rsh=1k
.endif
R1 p n rmod l=1u w=1u
.ends
",
        &[1.0, 2.0],
    );
}

/// By hand: the instance that takes no branch with the card has the deck's
/// own `rmod`, 5k a square.
#[test]
fn a_model_only_one_branch_defines_leaves_the_decks_card_to_the_others() {
    assert_resistances(
        &["MODE=1", "MODE=2"],
        "\
.model rmod r rsh=5k
.subckt rr p n MODE=1
.if (MODE==2)
.model rmod r rsh=2k
.endif
R1 p n rmod l=1u w=1u
.ends
",
        &[5.0, 2.0],
    );
}

/// By hand: the X line after `.endif` is the 1k or the 2k `inner` its own
/// instance defines. ngspice-46 gives 2 and 2, QSPICE 1 and 1.
#[test]
fn a_subcircuit_two_branches_define_is_the_taken_branchs_definition() {
    assert_resistances(
        &["MODE=1", "MODE=2"],
        "\
.subckt rr p n MODE=1
.if (MODE==2)
.subckt inner p n
R1 p n 2k
.ends
.else
.subckt inner p n
R1 p n 1k
.ends
.endif
Xi p n inner
.ends
",
        &[1.0, 2.0],
    );
}

/// By hand: the two instances of `rr` differ, and each has its own copy of
/// the subcircuit it is inside.
#[test]
fn branches_hold_instances_of_other_subcircuits() {
    assert_resistances(
        &["MODE=1", "MODE=2"],
        "\
.subckt one p n R=1k
R1 p n {R}
.ends
.subckt two p n
R1 p n 1k
R2 p n 1k
.ends
.subckt rr p n MODE=1
.if (MODE==2)
Xi p n two
.else
Xi p n one R={MODE*3k}
.endif
.ends
",
        &[3.0, 0.5],
    );
}

/// A condition reads the values known where it stands, as QSPICE reads it:
/// K is 1 there, whatever a later card gives it. ngspice-46 reads the last.
#[test]
fn a_condition_reads_the_values_known_where_it_stands() {
    let cards = "\
.subckt rr p n MODE=1
.param K={MODE}
.if (K==1)
R1 p n 1k
.else
R1 p n 2k
.endif
.param K=2
.ends
";
    assert_resistances(&["MODE=1", "MODE=3"], cards, &[1.0, 2.0]);
}

/// ngspice-46 and QSPICE both give 2: an instance sets a parameter only the
/// body defines, as it sets one of the `.subckt` line.
#[test]
fn an_instance_sets_a_parameter_the_body_defines() {
    assert_resistances(
        &["K=2", ""],
        "\
.subckt rr p n
.param K=1
.if (K==1)
R1 p n 1k
.else
R1 p n 2k
.endif
.ends
",
        &[2.0, 1.0],
    );
}

/// The voltages of `nodes` at the end of a transient run of 1 us.
fn voltages_after_1_us<const N: usize>(text: &str, nodes: [&str; N]) -> [f64; N] {
    let netlist = Netlist::parse(text).expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1e-6, 1e-7)
        .expect("the transient runs");
    nodes.map(|node| {
        let at = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .expect("the node is in the result");
        *result.voltages[at].last().expect("the run has points")
    })
}

/// The instance with MODE=1 and the one with MODE=2 of a cell with `cards`
/// start a node `m` at the voltages `expected`: 1 uF with 1 GOhm across it
/// still has them after 1 us.
fn assert_starting_voltages(cards: &str, expected: [f64; 2]) {
    let text = format!(
        "starting voltages\nX1 rr MODE=1\nX2 rr MODE=2\n.subckt rr MODE=1\nC1 m 0 1u\nR1 m 0 1g\n\
         {cards}.ends\n.tran 0.1u 1u\n.end\n"
    );
    let got = voltages_after_1_us(&text, ["X1.m", "X2.m"]);
    for (got, expected) in got.into_iter().zip(expected) {
        assert!(
            (got - expected).abs() < 1e-6,
            "{got}, not {expected}, with\n{cards}"
        );
    }
}

/// By hand: the `.ic` of the taken branch.
#[test]
fn a_starting_voltage_in_a_branch_is_the_instances_own() {
    assert_starting_voltages(
        "\
.if (MODE==2)
.ic v(m)=2
.else
.ic v(m)=1
.endif
",
        [1.0, 2.0],
    );
}

/// As ngspice-46 gives, and as a deck with each instance's own cards written
/// out: of the `.ic` cards an instance has, the last one counts, wherever
/// the blocks stand.
#[test]
fn the_last_starting_voltage_an_instance_has_counts() {
    assert_starting_voltages(
        "\
.ic v(m)=2
.if (MODE==1)
.ic v(m)=4
.endif
",
        [4.0, 2.0],
    );
    assert_starting_voltages(
        "\
.if (MODE==1)
.ic v(m)=4
.endif
.ic v(m)=2
",
        [2.0, 2.0],
    );
    assert_starting_voltages(
        "\
.if (MODE>=1)
.ic v(m)=2
.endif
.if (MODE==1)
.ic v(m)=4
.endif
",
        [4.0, 2.0],
    );
}

/// As ngspice-46 gives: the last `.nodeset` an instance has picks the state
/// its latch settles in.
#[test]
fn the_last_nodeset_an_instance_has_counts() {
    let netlist = Netlist::parse(
        "\
two latches
Vdd vdd 0 3
X1 a1 b1 vdd latch MODE=1
X2 a2 b2 vdd latch MODE=2
.subckt latch a b vdd MODE=1
M1 a b 0 0 nm w=10u l=1u
M2 b a 0 0 nm w=10u l=1u
R1 vdd a 10k
R2 vdd b 10k
.nodeset v(a)=0 v(b)=3
.if (MODE==1)
.nodeset v(a)=3 v(b)=0
.endif
.ends
.model nm nmos(level=1 vto=0.7 kp=100u)
.op
.end
",
    )
    .expect("the deck parses");
    let result = solve(&netlist);
    assert!(voltage(&result, "a1") > voltage(&result, "b1") + 1.0);
    assert!(voltage(&result, "b2") > voltage(&result, "a2") + 1.0);
}

/// As ngspice-46 gives: both instances start the node they share, and the
/// last one counts.
#[test]
fn of_two_instances_that_start_one_node_the_last_counts() {
    let text = "\
one node, two instances
X1 m rr V=1
X2 m rr V=2
C1 m 0 1u
.subckt rr p V=1
R1 p 0 1g
.ic v(p)={V}
.ends
.tran 0.1u 1u
.end
";
    let [got] = voltages_after_1_us(text, ["m"]);
    assert!((got - 2.0).abs() < 1e-6, "the node is {got}");
}

/// By hand: the file each branch includes gives its 1k or 2k.
#[test]
fn a_branch_includes_a_file_of_its_own() {
    let root = std::env::temp_dir().join(format!("rspice-if-include-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("a folder of the test's own");
    std::fs::write(root.join("one.inc"), "R1 p n 1k\n").expect("the first file");
    std::fs::write(
        root.join("two.lib"),
        ".lib slow\nR1 p n 2k\n.endl\n.lib fast\nR1 p n 7k\n.endl\n",
    )
    .expect("the second file");
    let text = deck(
        &["MODE=1", "MODE=2"],
        "\
.subckt rr p n MODE=1
.if (MODE==2)
.lib two.lib slow
.else
.include one.inc
.endif
.ends
",
    );
    let netlist = Netlist::parse_with_path(&text, &root.join("deck.cir")).expect("the deck parses");
    let result = solve(&netlist);
    std::fs::remove_dir_all(&root).expect("the test's own folder");
    assert!((voltage(&result, "n1") - 1.0).abs() < 1e-6);
    assert!((voltage(&result, "n2") - 2.0).abs() < 1e-6);
}

/// A name only the branch not taken defines is missing from the instance,
/// and is reported, never replaced by a default.
#[test]
fn a_value_no_taken_branch_defines_is_named_with_the_instance() {
    let error = refusal(
        &["MODE=2", "MODE=1"],
        "\
.subckt rr p n MODE=1
.if (MODE==2)
.param RV=2k
.endif
R1 p n {RV}
.ends
",
    );
    assert!(
        error.contains("line 10")
            && error.contains(
                "in subcircuit instance 'X2', 'R1' reads the parameter RV, which only an .if \
                 branch this instance does not take defines"
            ),
        "{error}"
    );
}

#[test]
fn a_condition_that_reads_nothing_defined_names_the_value_and_the_instance() {
    let error = refusal(
        &["MODE=1"],
        "\
.subckt rr p n MODE=1
.if (MODE==1 && SIZE>2)
R1 p n 1k
.endif
.ends
",
    );
    assert!(error.contains("SIZE"), "{error}");
}

/// ngspice-46 refuses these too, as a circular dependency.
#[test]
fn parameters_that_read_each_other_are_named_together() {
    for (cards, names) in [
        (
            ".param LEFF={L}\n.if (MODE==1)\n.param L={LEFF*3}\n.endif\n",
            "LEFF and L",
        ),
        (
            ".param A={B} B={C}\n.if (MODE==1)\n.param C={A}\n.endif\n",
            "A, B and C",
        ),
        (
            ".param RV={A}\n.param A={B}\n.if (MODE==1)\n.param B={A}\n.endif\n",
            "A and B",
        ),
    ] {
        let error = refusal(
            &["MODE=2", "MODE=1"],
            &format!(".subckt rr p n MODE=1 L=2 B=1 C=1\n{cards}R1 p n {{L*1k}}\n.ends\n"),
        );
        assert!(
            error.contains("instance X2: ")
                && error.contains(&format!("{names} depend on each other")),
            "{error}"
        );
    }
}

/// What a card sets for the whole deck cannot differ between instances, and
/// is nothing in a branch that none of them takes.
#[test]
fn a_whole_deck_card_is_refused_to_the_instance_that_takes_its_branch() {
    for card in [
        ".options temp=127",
        ".temp 127",
        ".tran 1n 10n",
        ".print dc v(n1)",
        ".global vdd",
        ".meas dc top max v(n1)",
        ".step temp list 0 100",
        ".data points MODE\n1\n2\n.enddata",
        ".connectrules rules\n+ L2E",
        ".hdl \"nosuch.va\"",
    ] {
        let cards = format!(
            ".subckt rr p n MODE=1\n.if (MODE==2)\n{card}\n.endif\nR1 p n 1k tc1=0.01\n.ends\n"
        );
        assert_resistances(&["MODE=1"], &cards, &[1.0]);
        let error = refusal(&["MODE=1", "MODE=2"], &cards);
        let head = card.split(' ').next().unwrap_or_default().to_uppercase();
        assert!(
            error.contains(&head)
                && error.contains("line 8")
                && error.contains("instance 'X2'")
                && error.contains("the parameter MODE")
                && error.contains("outside the .if"),
            "{card}: {error}"
        );
    }
}

/// No X line sets MODE, so every instance has its default, and the card
/// counts for the whole deck. By hand: 1k at 127 C with 1 % for each kelvin
/// above 27 C is 2k.
#[test]
fn a_whole_deck_card_stays_in_a_branch_every_instance_takes_by_default() {
    for (default, kilohms) in [("1", 1.0), ("2", 2.0), ("{HOT+1}", 2.0)] {
        assert_resistances(
            &["", ""],
            &format!(
                ".param HOT=1\n.subckt rr p n MODE={default}\n.if (MODE==2)\n.options temp=127\n\
                 .endif\nR1 p n 1k tc1=0.01\n.ends\n"
            ),
            &[kilohms, kilohms],
        );
    }
}

/// The conditions of a block are read in the order written, up to the first
/// that holds, so one that cannot be read matters to the instances that
/// reach it.
#[test]
fn a_condition_that_cannot_be_read_is_refused_to_the_instance_that_reaches_it() {
    let cards = "\
.subckt rr p n MODE=1
.if (MODE==1)
R1 p n 1k
.elseif (NOSUCH==2)
R1 p n 2k
.else
R1 p n 3k
.endif
.ends
";
    assert_resistances(&["MODE=1", ""], cards, &[1.0, 1.0]);
    let error = refusal(&["MODE=1", "MODE=2"], cards);
    assert!(
        error.contains("instance 'X2'") && error.contains("NOSUCH"),
        "{error}"
    );
}

/// What the program files a branch's model or subcircuit under is not what
/// the deck calls it.
#[test]
fn a_refusal_names_what_a_branch_declares_as_the_deck_does() {
    for (cards, named) in [
        (
            ".model MM NMOS(level=999)\nM1 p p n n MM\n",
            "model 'rr::MM'",
        ),
        (".model DD D(is={NOSUCH})\nD1 p n DD\n", "model 'rr::DD'"),
        (
            ".subckt leaf a b\nR1 a b 1k\n.ends\nX1 p leaf\n",
            "'rr.leaf' declares 2 port(s)",
        ),
        (
            ".subckt leaf a b K={NOSUCH}\nR1 a b {K}\n.ends\nX1 p n leaf\n",
            "RR.LEAF",
        ),
        (".model VV nosuchmodule(k=1)\nN1 p n VV\n", "RR::VV"),
    ] {
        let error = refusal(
            &["MODE=2"],
            &format!(
                ".subckt rr p n MODE=1\n.if (MODE==1)\nR1 p n 1k\n.else\n{cards}.endif\n.ends\n"
            ),
        );
        assert!(error.contains(named) && !error.contains('@'), "{error}");
    }
}

/// A condition no instance can change is decided as the deck is read, and
/// its branch takes any card a deck takes. By hand: 1k at 127 C with 1 %
/// for each kelvin above 27 C is 2k.
#[test]
fn a_whole_deck_card_stays_in_a_branch_the_deck_decides() {
    assert_resistances(
        &["MODE=1"],
        "\
.param HOT=1
.subckt rr p n MODE=1
.if (HOT==1)
.options temp=127
.endif
R1 p n 1k tc1=0.01
.ends
",
        &[2.0],
    );
}

/// By hand: 1k at the first point, 2k at the second.
#[test]
fn a_stepped_parameter_moves_an_instance_to_another_branch() {
    let text = deck(
        &["MODE={P}"],
        "\
.param P=1
.subckt rr p n MODE=1
.if (MODE==2)
R1 p n 2k
.else
R1 p n 1k
.endif
.ends
",
    );
    let netlist = Netlist::parse(&text).expect("the deck parses");
    let results = Engine::new(SimulationConfig::default())
        .run_step(&netlist, "P", &[1.0, 2.0, 1.0])
        .expect("the sweep runs");
    let got = results
        .iter()
        .map(|(_, result)| voltage(result, "n1"))
        .collect::<Vec<_>>();
    for (got, expected) in got.iter().zip([1.0, 2.0, 1.0]) {
        assert!((got - expected).abs() < 1e-6, "{got} is not {expected}");
    }
}

/// `.step X2:R9:R` steps the resistor of the branch the second instance takes,
/// and leaves the first instance its own. By hand: 1k stays, 2k becomes 7k.
#[test]
fn a_stepped_device_is_the_one_in_the_branch_the_instance_takes() {
    let text = deck(
        &["MODE=1", "MODE=2"],
        "\
.subckt rr p n MODE=1
.if (MODE==2)
R9 p n 2k
.else
R1 p n 1k
.endif
.ends
.step X2:R9:R list 7k 8k
",
    );
    let netlist = Netlist::parse(&text).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let steps = netlist
        .analyses
        .iter()
        .filter_map(|analysis| match analysis {
            rspice_core::netlist::AnalysisCommand::Step(step) => Some(step.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let limits =
        rspice_core::engine::StepPlanLimits::from_resource_limits(engine.config().resource_limits);
    let plan = engine
        .plan_step_commands_with_abort(&netlist, &steps, limits, &NoAbort)
        .expect("the sweep is planned");
    for (run, expected) in [7.0, 8.0].into_iter().enumerate() {
        let point = engine
            .materialize_step_run_with_abort(&plan, run, &NoAbort)
            .expect("the point is made");
        let result = solve(point.netlist());
        assert!((voltage(&result, "n1") - 1.0).abs() < 1e-6);
        assert!((voltage(&result, "n2") - expected).abs() < 1e-6);
    }
}

/// Every Monte Carlo sample decides the block with its own values. By hand:
/// a sample of RV under 1k has 1k, and any other 3k.
#[test]
fn each_monte_carlo_sample_decides_the_block() {
    let text = deck(
        &["RV={RP}"],
        "\
.param RP=1k
.subckt rr p n RV=1k
.if (RV<1k)
R1 p n 1k
.else
R1 p n 3k
.endif
.ends
",
    );
    let netlist = Netlist::parse(&text).expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_monte_carlo(&netlist, 24, 7)
        .expect("the samples run");
    assert_eq!(result.num_failures, 0);
    let samples = &result.variables["V(N1)"].samples;
    let of = |kilohms: f64| {
        let same = |sample: &&f64| (**sample - kilohms).abs() < 1e-6;
        samples.iter().filter(same).count()
    };
    assert_eq!(of(1.0) + of(3.0), 24, "{samples:?}");
    assert!(of(1.0) > 0 && of(3.0) > 0, "{samples:?}");
}

/// A node inside an instance is found through the branch the instance takes:
/// the second one's `Xi` is wired the other way round.
#[test]
fn a_node_name_is_followed_through_the_branch_the_instance_takes() {
    let netlist = Netlist::parse(
        "\
wired either way
V1 a 0 1
X1 a b rr MODE=1
X2 a c rr MODE=2
.subckt leaf p n
R1 p m 1k
R2 m n 1k
.ends
.subckt rr p n MODE=1
.if (MODE==2)
Xi n p leaf
.else
Xi p n leaf
.endif
R3 n 0 1k
.ends
.op
.end
",
    )
    .expect("the deck parses");
    let follow = |name: &str| Engine::resolve_hierarchical_node_name(&netlist, name);
    let same = |found: Option<String>, node: &str| {
        assert!(
            found
                .as_deref()
                .is_some_and(|found| found.eq_ignore_ascii_case(node)),
            "{found:?} is not {node}"
        );
    };
    same(follow("x1.xi.p"), "a");
    same(follow("x2.xi.p"), "c");
    same(follow("x2.xi.m"), "X2.Xi.m");
}

/// A branch is read when any instance takes it, and unread when none does.
/// Without an instance nothing says which branch would be taken.
#[test]
fn the_source_no_instance_reads_is_the_branches_none_takes() {
    let cards = "\
.subckt rr p n MODE=1
.if (MODE==2)
R1 p n 2k
.elseif (MODE==3)
R1 p n 3k
R2 p n 3k
.else
R1 p n 1k
.endif
.ends
";
    let unused = |settings: &[&str]| {
        Netlist::parse(&deck(settings, cards))
            .expect("the deck parses")
            .root_reading()
            .unused
            .into_iter()
            .map(|region| {
                assert_eq!(
                    region.reason,
                    UnreadSourceReason::NoInstanceBranch {
                        subcircuit: "rr".to_owned()
                    }
                );
                region.lines
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(unused(&["MODE=1", "MODE=2"]), [10..=11]);
    assert_eq!(unused(&["MODE=3"]), [6..=6, 11..=11]);
    assert!(unused(&[]).is_empty());
}

/// The two branches of a block are never in one instance, so a name may
/// stand in both; a name inside and outside the block stands twice in an
/// instance that takes the branch, and in no other.
#[test]
fn an_element_name_is_free_again_only_in_another_branch() {
    let block = ".if (MODE==2)\nR1 p n 2k\n.endif\n";
    for (body, said) in [
        (format!("R1 p n 1k\n{block}"), "Duplicate"),
        (format!("{block}R1 p n 1k\n"), "'X2.R1' collides"),
    ] {
        let cards = format!(".subckt rr p n MODE=1\n{body}.ends\n");
        let error = refusal(&["MODE=1", "MODE=2"], &cards);
        assert!(error.contains("X2") && error.contains(said), "{error}");
        assert_resistances(&["MODE=1"], &cards, &[1.0]);
    }
}

/// By hand: with unity coupling the secondary voltage is the primary's times
/// the square root of the ratio of the inductances, 1 and 2.
#[test]
fn both_branches_couple_windings_of_the_same_names() {
    let netlist = Netlist::parse(
        "\
coupled windings
V1 a 0 dc 0 ac 1
X1 a b rr MODE=1
X2 a c rr MODE=2
Rb b 0 1meg
Rc c 0 1meg
.subckt rr p s MODE=1
.if (MODE==2)
L1 p 0 1m
L2 s 0 4m
K1 L1 L2 1
.else
L1 p 0 1m
L2 s 0 1m
K1 L1 L2 1
.endif
.ends
.ac lin 1 100k 100k
.end
",
    )
    .expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1e5])
        .expect("the sweep runs");
    for (node, ratio) in [("b", 1.0), ("c", 2.0)] {
        let at = result[0]
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .expect("the node is in the result");
        let got = result[0].voltages[at].norm();
        assert!((got - ratio).abs() < 1e-3, "{node} is {got}");
    }
}

/// By hand: a uniform RC line of 1k a metre is 1k or 2k at DC for 1 m or
/// 2 m. Its card makes the ladder as the deck is read, so the line stands in
/// the card's branch.
#[test]
fn a_line_whose_card_builds_it_stands_with_the_card() {
    let cards = |inside: &str, outside: &str| {
        format!(
            "\
.subckt rr p n MODE=1
.if (MODE==2)
.model line urc (k=2 fmax=1g rperl=1k cperl=1p)
{inside}.else
.model line urc (k=2 fmax=1g rperl=1k cperl=1p)
U1 p n 0 line l=1
.endif
{outside}.ends
"
        )
    };
    let settings = ["MODE=1", "MODE=2"];
    assert_resistances(&settings, &cards("U1 p n 0 line l=2\n", ""), &[1.0, 2.0]);
    let error = refusal(&settings, &cards("", "U2 p n 0 line l=2\n"));
    assert!(
        error.contains("line 13")
            && error.contains("'U2' uses the model 'LINE'")
            && error.contains("can differ between instances"),
        "{error}"
    );
}

/// By hand: the derived card keeps its own 2k a square. One that stands
/// outside the branch its base is in has no base every instance shares.
#[test]
fn a_model_derived_from_a_branchs_card_stands_with_it() {
    let cards = |inside: &str, outside: &str| {
        format!(
            "\
.subckt rr p n MODE=1
.if (MODE==2)
.model base r rsh=1k
{inside}.else
R1 p n 1k
.endif
{outside}.ends
"
        )
    };
    let derived = ".model wide AKO:base r (rsh=2k)\nR1 p n wide l=1u w=1u\n";
    assert_resistances(&["MODE=1", "MODE=2"], &cards(derived, ""), &[1.0, 2.0]);
    let error = refusal(&["MODE=2"], &cards("", ".model wide AKO:base r (rsh=2k)\n"));
    assert!(
        error.contains("line 10")
            && error.contains("AKO base model 'BASE' of 'WIDE' is defined in an .if branch"),
        "{error}"
    );
}

/// A subcircuit whose instances with `MODE=2` have `branch`, which starts at
/// line 4 of [`deck`] and two lines further down for each instance.
fn choosing(branch: &str) -> String {
    format!(".subckt rr p n MODE=1\n.if (MODE==2)\n{branch}.else\nR1 p n 1k\n.endif\n.ends\n")
}

/// A card that cannot be read in a branch is an error of the instance that
/// takes the branch, on the card's line, whether the card is refused as it
/// is read or once the whole deck is. To the others, and in a subcircuit
/// without an instance, it is nothing.
#[test]
fn an_unreadable_card_in_a_branch_is_refused_to_the_instance_that_takes_it() {
    for (branch, line, said) in [
        ("@@@ what is this\n", 8, "Expected identifier"),
        (".param rv=\n", 8, "Expected value for parameter 'RV'"),
        ("D1 p n\n", 8, "Model is required for device D1"),
        (".func f(x\n", 8, "Expected ')'"),
        ("R1 p n 2k\nQ1 p\n@@@\n", 9, "Expected node name"),
        // A block and a subcircuit inside the branch.
        (
            ".if\nR1 p n 2k\n.endif\n",
            8,
            ".if/.elseif requires a condition expression",
        ),
        (
            ".if (nosuch>1)\nR1 p n 2k\n.endif\n",
            8,
            "Undefined parameter: NOSUCH",
        ),
        (
            ".subckt in a b\nR1 a\n.ends\nR1 p n 2k\n",
            9,
            "Expected node name",
        ),
        (
            ".subckt\nR1 p n 2k\n.ends\n",
            8,
            ".SUBCKT requires a subcircuit name",
        ),
        // Refused once every card is read.
        ("R1 p n 2k nosuch\n", 8, "unknown model 'NOSUCH'"),
        ("K1 L1 L2 0.9\n", 8, "Undefined inductor L1"),
        (
            ".model dx ako:nosuch d\n",
            8,
            "AKO base model 'NOSUCH' of 'rr::DX' is not defined",
        ),
        (
            ".model a1 ako:a2 d\n.model a2 ako:a1 d\n",
            8,
            "inherits from itself",
        ),
        (".ic v(p=1\n", 8, "Expected ')'"),
        (
            "YADC A1 p n nosuch\n",
            8,
            "the deck defines no model NOSUCH",
        ),
    ] {
        let cards = choosing(branch);
        let error = Netlist::parse(&deck(&["MODE=1", "MODE=2"], &cards))
            .expect_err("an instance takes the branch")
            .to_string();
        let place = format!("Syntax error at line {line}: in subcircuit instance 'X2', ");
        assert!(
            error.starts_with(&place) && error.contains(said),
            "`{branch}`: {error}"
        );
        for settings in [&["MODE=1", ""][..], &[]] {
            let netlist = Netlist::parse(&deck(settings, &cards))
                .unwrap_or_else(|error| panic!("`{branch}` with {settings:?}: {error}"));
            assert!(netlist.diagnostics.is_empty(), "{:?}", netlist.diagnostics);
        }
        assert_resistances(&["MODE=1", ""], &cards, &[1.0, 1.0]);
    }
}

/// The instance is named by its full path, and a branch inside the branch
/// taken is refused as the outer one is.
#[test]
fn an_unreadable_card_names_the_instance_inside_another() {
    let cards = "\
.subckt rr p n MODE=1
X1 p n leaf WIDE={MODE==3}
.ends
.subckt leaf p n WIDE=0
R1 p n 1k
.if (WIDE==1)
.if (WIDE>0)
@@@
.endif
.endif
.ends
";
    let error = refusal(&["MODE=2", "MODE=3"], cards);
    assert!(
        error.starts_with("Syntax error at line 13: in subcircuit instance 'X2.X1', "),
        "{error}"
    );
    assert_resistances(&["MODE=2"], cards, &[1.0]);
}

/// An `.ends` with no `.subckt` in its branch leaves the deck unbalanced for
/// every instance.
#[test]
fn an_ends_inside_a_branch_is_refused_whoever_takes_the_branch() {
    let error = refusal(&["MODE=1"], &choosing("R1 p n 2k\n.ends\n"));
    assert!(
        error.contains("stands inside the .if branch opened at line 5"),
        "{error}"
    );
}

/// A sweep can take an instance to a branch the deck as written leaves out.
#[test]
fn a_step_that_takes_an_unreadable_branch_is_refused() {
    let text = deck(&["MODE={P}"], &format!(".param P=1\n{}", choosing("@@@\n")));
    let netlist = Netlist::parse(&text).expect("no instance takes the branch as written");
    let error = Engine::new(SimulationConfig::default())
        .run_step(&netlist, "P", &[1.0, 2.0])
        .expect_err("the second point takes the branch")
        .to_string();
    assert!(
        error.contains("line 7: in subcircuit instance 'X1', Expected identifier"),
        "{error}"
    );
}

/// The card's file is named when the deck includes it, and a branch can be
/// a file of its own.
#[test]
fn an_unreadable_card_of_an_included_branch_names_its_file() {
    let root = std::env::temp_dir().join(format!("rspice-if-unread-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("a folder of the test's own");
    std::fs::write(root.join("wide.inc"), "* wide\nR1 p n 2k\n@@@\n").expect("the include");
    let parse = |setting: &str| {
        let text = deck(&[setting], &choosing(".include wide.inc\n"));
        Netlist::parse_with_path(&text, &root.join("deck.cir"))
    };
    let (taken, not_taken) = (parse("MODE=2"), parse("MODE=1"));
    std::fs::remove_dir_all(&root).expect("the test's own folder");
    let error = taken
        .expect_err("the instance takes the branch")
        .to_string();
    let (place, said) = error
        .split_once(": in subcircuit instance 'X1', ")
        .unwrap_or_else(|| panic!("{error}"));
    assert!(place.starts_with("Syntax error at line 3: "), "{error}");
    assert!(place.contains("wide.inc"), "{error}");
    assert!(said.starts_with("Expected identifier"), "{error}");
    assert!(not_taken.is_ok());
}

/// What the parser warns of on a branch's cards counts when an instance
/// takes the branch.
#[test]
fn a_warning_about_a_branch_needs_an_instance_that_takes_it() {
    let said = |settings: &[&str]| {
        let netlist = Netlist::parse(&deck(settings, &choosing("R1 p n\n.bogus\n")))
            .expect("the deck parses");
        let said = netlist.diagnostics.iter();
        said.map(|said| (said.line, said.code.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        said(&["MODE=1", "MODE=2"]),
        [
            (8, "xyce_resistor_missing_value".to_owned()),
            (9, "unsupported-dot-command".to_owned())
        ]
    );
    assert!(said(&["MODE=1"]).is_empty());
    assert!(said(&[]).is_empty());
}
