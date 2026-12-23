//! What the page says of a name that the `.if` branches of a subcircuit
//! define differently for its instances.

use super::*;

/// Two instances that take the first two of three branches, as the page
/// opens it: `rv` is 1k on line 8, 2k on line 10 and 3k on line 12.
const CHOICE: &str = "\
hover
X1 a 0 cell MODE=1
X2 b 0 cell MODE=2
I1 0 a 1m
I2 0 b 1m
.subckt cell p n MODE=1
.if (MODE==1)
.param rv=1k
.elseif (MODE==2)
.param rv=2k
.else
.param rv=3k
.endif
R1 p n {rv}
.ends
.end
";

/// An instance of `cell` for each of `modes`, and `body`, whose first line
/// is line 3 of the deck and one further down for each instance.
fn cell(modes: &[u32], body: &str) -> String {
    let mut deck = String::from("hover\n");
    for (index, mode) in modes.iter().enumerate() {
        deck.push_str(&format!("X{index} n{index} 0 cell MODE={mode}\n"));
    }
    deck.push_str(&format!(".subckt cell p n MODE=1\n{body}.ends\n.end\n"));
    deck
}

/// The value and the detail line of the hover on the `offset`th byte of the
/// first `needle` in `deck`.
fn said(deck: &str, needle: &str, offset: usize) -> (Option<String>, Option<String>) {
    let mut harness = validated(deck);
    let hover = hover_on(&mut harness, deck, needle, offset).expect("a value is there");
    (hover.value, hover.detail)
}

#[track_caller]
fn assert_says(deck: &str, needle: &str, offset: usize, value: Option<&str>, detail: Option<&str>) {
    let (got_value, got_detail) = said(deck, needle, offset);
    assert_eq!(
        (got_value.as_deref(), got_detail.as_deref()),
        (value, detail),
        "`{needle}` in\n{deck}"
    );
}

/// A definition gives the value it writes, a use the values of the branches
/// some instance takes, and a branch none takes says so.
#[test]
fn a_name_two_instances_define_differently_has_both_values() {
    assert_says(CHOICE, "rv=1k", 0, Some("1k"), None);
    assert_says(CHOICE, "rv=2k", 0, Some("2k"), None);
    assert_says(
        CHOICE,
        "rv=3k",
        0,
        None,
        Some("not read: in an .if branch that no instance of cell takes"),
    );
    assert_says(
        CHOICE,
        "{rv}",
        1,
        Some("1k or 2k"),
        Some("depends on the instance: lines 8 and 10"),
    );
}

#[test]
fn three_values_are_listed_in_the_order_written() {
    let deck = CHOICE.replace("I2 0 b 1m", "X3 b 0 cell MODE=3");
    assert_says(
        &deck,
        "{rv}",
        1,
        Some("1k, 2k or 3k"),
        Some("depends on the instance: lines 8, 10 and 12"),
    );
    assert_says(&deck, "rv=3k", 0, Some("3k"), None);
}

/// With one of the branches taken the page reads as it does for a deck that
/// decides the block itself.
#[test]
fn a_name_every_instance_defines_alike_has_the_one_value() {
    let deck = CHOICE.replace("MODE=1\nX2", "MODE=2\nX2");
    assert_says(&deck, "{rv}", 1, Some("2k"), Some("defined line 10"));
    assert_says(&deck, "rv=2k", 0, Some("2k"), None);
    assert_says(
        &deck,
        "rv=1k",
        0,
        None,
        Some("not read: in an .if branch that no instance of cell takes"),
    );
}

/// A use inside a branch is read only by the instances that take it.
#[test]
fn a_use_inside_a_branch_has_that_branchs_value() {
    let body = "\
.if (MODE==1)
.param rv=1k
R1 p n {rv}
.else
.param rv=2k
R1 p n {2*rv}
.endif
";
    let deck = cell(&[1, 2], body);
    assert_says(&deck, "{rv}", 1, Some("1k"), Some("defined line 6"));
    assert_says(&deck, "2*rv", 2, Some("2k"), Some("defined line 9"));
    assert_says(&deck, "2*rv", 1, Some("4k"), None);
}

#[test]
fn a_block_inside_a_branch_is_read_by_the_instances_that_reach_it() {
    let body = "\
.if (MODE>1)
.if (MODE==2)
.param rv=2k
.else
.param rv=3k
.endif
.else
.param rv=1k
.endif
R1 p n {rv}
";
    let deck = cell(&[1, 2, 3], body);
    assert_says(&deck, "rv=1k", 0, Some("1k"), None);
    assert_says(&deck, "rv=2k", 0, Some("2k"), None);
    assert_says(&deck, "rv=3k", 0, Some("3k"), None);
    assert_says(
        &deck,
        "{rv}",
        1,
        Some("2k, 3k or 1k"),
        Some("depends on the instance: lines 8, 10 and 13"),
    );
    // Without the instance that reaches it, the inner branch binds nothing.
    let deck = cell(&[1, 2], body);
    assert_says(
        &deck,
        "rv=3k",
        0,
        None,
        Some("not read: in an .if branch that no instance of cell takes"),
    );
    assert_says(
        &deck,
        "{rv}",
        1,
        Some("2k or 1k"),
        Some("depends on the instance: lines 7 and 12"),
    );
}

/// The definition before the block is that of the instances that take no
/// branch which defines the name again.
#[test]
fn a_definition_a_branch_overrides_holds_for_the_other_instances() {
    let body = "\
.param rv=5k
.if (MODE==2)
.param rv=2k
.endif
R1 p n {rv}
";
    let deck = cell(&[1, 2], body);
    assert_says(&deck, "rv=5k", 0, Some("5k"), None);
    assert_says(&deck, "rv=2k", 0, Some("2k"), None);
    assert_says(
        &deck,
        "{rv}",
        1,
        Some("5k or 2k"),
        Some("depends on the instance: lines 5 and 7"),
    );
    // No instance is left the first definition: the later one is every
    // reader's, on the first one's line too.
    let deck = cell(&[2], body);
    assert_says(&deck, "rv=5k", 0, Some("2k"), Some("defined line 6"));
    assert_says(&deck, "{rv}", 1, Some("2k"), Some("defined line 6"));
    // A definition after the block is every instance's.
    let after = "\
.if (MODE==2)
.param rv=2k
.endif
.param rv=7k
R1 p n {rv}
";
    let deck = cell(&[1, 2], after);
    assert_says(&deck, "{rv}", 1, Some("7k"), Some("defined line 8"));
    assert_says(&deck, "rv=2k", 0, Some("7k"), Some("defined line 8"));
    // So is one of the deck's own, where the branch defines none.
    let outer = ".if (MODE==2)\n.param rv=2k\n.endif\nR1 p n {rv}\n";
    let deck = cell(&[1, 2], outer).replace(".end\n", ".param rv=9k\n.end\n");
    assert_says(
        &deck,
        "{rv}",
        1,
        Some("2k or 9k"),
        Some("depends on the instance: lines 6 and 10"),
    );
}

#[test]
fn an_expression_has_a_value_for_each_definition_of_the_name_it_uses() {
    let body = "\
.if (MODE==1)
.param rv=1k
.else
.param rv=2k
.endif
.param half={rv/2}
R1 p n {3*rv}
R2 p n {half}
";
    let deck = cell(&[1, 2], body);
    let lines = Some("depends on the instance: lines 6 and 8");
    assert_says(&deck, "3*rv", 1, Some("3k or 6k"), lines);
    // A name defined once has the values of the name its own text uses.
    assert_says(&deck, "half=", 0, Some("500 or 1k"), lines);
    assert_says(&deck, "{half}", 1, Some("500 or 1k"), lines);
    // Two definitions of one value give the value once.
    let deck = deck.replace("rv=2k", "rv=1000");
    assert_says(&deck, "3*rv", 1, Some("3k"), lines);
}

/// Which values of two such names go together no list of values says.
#[test]
fn an_expression_with_two_such_names_has_no_value() {
    let body = "\
.if (MODE==1)
.param ra=1k rb=3k
.else
.param ra=2k rb=4k
.endif
R1 p n {ra+rb}
";
    let deck = cell(&[1, 2], body);
    assert_says(&deck, "ra+rb", 2, None, Some("depends on the instance"));
    assert_says(
        &deck,
        "ra+rb",
        0,
        Some("1k or 2k"),
        Some("depends on the instance: lines 6 and 8"),
    );
}

#[test]
fn a_function_the_branches_define_gives_each_instance_its_value() {
    let body = "\
.if (MODE==1)
.func size(x) {x*1k}
.else
.func size(x) {x*2k}
.endif
R1 p n {size(3)}
";
    assert_says(
        &cell(&[1, 2], body),
        "size(3)",
        0,
        Some("3k or 6k"),
        Some("depends on the instance: lines 6 and 8"),
    );
}

/// The branches an instance takes are also those of the instances inside it
/// that read its parameters.
#[test]
fn a_nested_subcircuit_reads_the_branch_of_the_instance_around_it() {
    let body = "\
.if (MODE==1)
.param rv=1k
.else
.param rv=2k
.endif
.subckt inner a b
R1 a b {rv}
.ends
X1 p n inner
";
    assert_says(
        &cell(&[1, 2], body),
        "{rv}",
        1,
        Some("1k or 2k"),
        Some("depends on the instance: lines 6 and 8"),
    );
}

/// Nothing says which branch an instance would take, so each definition has
/// its own value and a use none.
#[test]
fn a_subcircuit_without_an_instance_says_what_a_name_depends_on() {
    let deck = CHOICE
        .replace("X1 a 0 cell MODE=1\n", "* one\n")
        .replace("X2 b 0 cell MODE=2\n", "* two\n");
    for (needle, value) in [("rv=1k", "1k"), ("rv=2k", "2k"), ("rv=3k", "3k")] {
        assert_says(&deck, needle, 0, Some(value), None);
    }
    assert_says(
        &deck,
        "{rv}",
        1,
        None,
        Some("depends on the instance: lines 8, 10 and 12"),
    );
}

/// A name in a branch no instance takes is missed by nothing.
#[test]
fn problems_leave_out_a_branch_no_instance_takes() {
    let body = "\
.if (MODE==1)
R1 p n 1k
.else
D1 p n nosuch
@@@
.endif
";
    let found = |deck: &str| {
        let harness = validated(deck);
        let found = harness.state.netlist.diagnostics.iter();
        found
            .map(|found| (found.line.map(|line| line + 1), found.message.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(found(&cell(&[1], body)), []);
    assert_eq!(found(&cell(&[], body)), []);
    let taken = found(&cell(&[1, 2], body));
    assert_eq!(taken.len(), 1, "{taken:?}");
    assert_eq!(taken[0].0, Some(9), "{taken:?}");
    assert!(
        taken[0].1.contains("in subcircuit instance 'X1', "),
        "{taken:?}"
    );
    let unknown = found(&cell(&[1, 2], &body.replace("@@@\n", "")));
    assert_eq!(unknown.len(), 1, "{unknown:?}");
    assert_eq!(unknown[0].0, Some(8), "{unknown:?}");
    assert!(unknown[0].1.contains("nosuch"), "{unknown:?}");
}
