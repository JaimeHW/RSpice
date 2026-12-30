//! Find references and Rename over a deck and the file it includes, as the
//! editor's commands answer them.

use super::super::fixtures::{DECK_INCLUDE, seed_deck};
use super::*;
use crate::workbench::code::tests::{SourceHarness, harness};

/// A deck reading `root`, which includes the fixture's include reading
/// `include`, open beside it. The editor shows the deck.
fn deck(root: &str, include: &str) -> SourceHarness {
    let mut harness = harness();
    seed_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        root,
        include,
    );
    harness
}

/// The text of the open deck's file `include`, the deck itself for `None`.
fn file_text(harness: &SourceHarness, include: Option<&str>) -> String {
    harness
        .state
        .netlist
        .decks
        .first_snapshot()
        .and_then(|deck| deck.file(include).cloned())
        .map(|file| file.text.as_str().to_owned())
        .expect("the file is open")
}

/// Put the caret on the start of `word` in the shown text, after `after`.
fn caret_on(harness: &mut SourceHarness, after: &str, word: &str) {
    let text = &harness.model.simulation.source.netlist_content;
    let from = text.find(after).expect("the text holds the anchor");
    let byte = from
        + text[from..]
            .find(word)
            .expect("the word follows the anchor");
    harness.state.netlist.cursor_char_index = text[..byte].chars().count();
}

/// The file, line and text of each row the References page lists.
fn listed(harness: &SourceHarness) -> Vec<(String, Option<String>, usize, String)> {
    harness
        .wb
        .source_references
        .as_ref()
        .expect("the References page holds a list")
        .rows
        .iter()
        .map(|row| {
            (
                row.logical_path.clone(),
                row.include.clone(),
                row.line,
                row.text.clone(),
            )
        })
        .collect()
}

const INCLUDE_INCLUDE: &str = ".include \"models/resistor.inc\"\n";

#[test]
fn a_parameter_is_found_on_a_continuation_line_and_in_the_file_the_deck_includes() {
    let root = format!(
        "amp_tb\n{INCLUDE_INCLUDE}.param w=2u\nM1 d g 0 0 nch L=1u\n+ W={{w}}\nX1 a b cell\n.end\n"
    );
    let include = ".subckt cell a b\nR1 a b {w*1k}\n.ends cell\n";
    let mut harness = deck(&root, include);
    caret_on(&mut harness, ".param", "w=");

    let said = find_references(&harness.model, &mut harness.state.netlist, &mut harness.wb)
        .expect("the parameter has places");

    let rows = listed(&harness);
    let root_name = rows[0].0.clone();
    assert_eq!(
        rows,
        [
            (root_name.clone(), None, 3, ".param w=2u".to_owned()),
            (root_name, None, 5, "+ W={w}".to_owned()),
            (
                "resistor.inc".to_owned(),
                Some(DECK_INCLUDE.to_owned()),
                2,
                "R1 a b {w*1k}".to_owned()
            ),
        ]
    );
    assert_eq!(said, "Parameter w is written in 3 places in 2 files.");

    // Following the include's row opens the include on that line.
    open_row(&mut harness, 2).expect("the include opens at the row");
    assert_eq!(harness.state.netlist.front.include(), Some(DECK_INCLUDE));
    assert_eq!(harness.state.netlist.cursor_line, 1);
}

/// Open the place the References page's row `row` names, as a click does.
fn open_row(harness: &mut SourceHarness, row: usize) -> Result<(), String> {
    let list = harness.wb.source_references.as_ref().expect("a list");
    let ReferencesIn::Deck(deck) = list.source else {
        panic!("the list is of a deck: {:?}", list.source);
    };
    let row = list.rows[row].clone();
    open_deck_place(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        &mut harness.wb,
        Some(deck),
        (row.include.as_deref(), row.line, row.column),
    )
}

/// Whether the References page says the source changed since its list.
fn out_of_date(harness: &mut SourceHarness) -> bool {
    settle_deck_references(&harness.model, &harness.state.netlist, &mut harness.wb);
    harness.wb.source_references.as_ref().expect("a list").stale
}

/// A list stands for the deck it was made of: another tab in front does not
/// put it out of date, its rows open that deck whichever is in front, and
/// only a change of one of its files does.
#[test]
fn a_references_list_keeps_to_its_deck_and_goes_out_of_date_only_by_an_edit() {
    use crate::workbench::documents::deck_files::{DeckFiles, OpenDeck, show_deck};
    let root = format!("amp_tb\n{INCLUDE_INCLUDE}.param w=2u\nR2 a 0 {{w}}\n.end\n");
    let mut harness = deck(&root, "R1 a 0 {w*1k}\n");
    let listed_deck = harness.state.netlist.front_deck_id().expect("the deck");
    caret_on(&mut harness, ".param", "w=");
    find_references(&harness.model, &mut harness.state.netlist, &mut harness.wb)
        .expect("the parameter has places");

    open_row(&mut harness, 2).expect("the include opens");
    assert_eq!(harness.state.netlist.front.include(), Some(DECK_INCLUDE));
    assert!(!out_of_date(&mut harness), "an include came to the front");

    let other = DeckFiles::from(OpenDeck::in_memory("other.cir", "other\nR1 a 0 1\n.end\n"));
    let id = other.id;
    harness.state.netlist.decks.put(other);
    assert!(show_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        id
    ));
    assert!(!out_of_date(&mut harness), "another deck came to the front");

    open_row(&mut harness, 1).expect("the listed deck opens");
    assert_eq!(harness.state.netlist.front_deck_id(), Some(listed_deck));
    assert_eq!(harness.state.netlist.requested_line, Some(4));
    assert_eq!(
        harness.model.simulation.source.netlist_content.as_str(),
        root
    );

    let mut rename = renamed_to(&mut harness, "R2 ", "a", "b");
    commit_rename(&mut harness.model, &mut harness.state.netlist, &mut rename)
        .expect("the node is renamed");
    assert!(out_of_date(&mut harness), "a file of the deck was edited");
}

#[test]
fn renaming_a_subcircuit_changes_both_files_and_undoes_in_one_step() {
    let root = format!("amp_tb\n{INCLUDE_INCLUDE}X1 a b cell\nX2 b 0 cell\n.end\n");
    let include = ".subckt cell a b\nR1 a b 1k\n.ends cell\n";
    let mut harness = deck(&root, include);
    caret_on(&mut harness, "X1", "cell");

    let mut rename = DeckRename::at_caret(
        &harness.model,
        &mut harness.state.netlist,
        harness.wb.messages(),
    )
    .expect("the subcircuit can be renamed");
    assert_eq!(
        rename.reach,
        (4, 2),
        "four places in two files, before a name is typed"
    );
    rename.replacement = "core".to_owned();
    let plan = rename.plan().clone().expect("nothing refuses");
    assert_eq!((plan.places, plan.file_count()), (4, 2));

    commit_rename(&mut harness.model, &mut harness.state.netlist, &mut rename)
        .expect("the rename is made");
    let renamed_root = root.replace("cell", "core");
    assert_eq!(file_text(&harness, None), renamed_root);
    assert_eq!(
        file_text(&harness, Some(DECK_INCLUDE)),
        ".subckt core a b\nR1 a b 1k\n.ends core\n"
    );

    // One Undo takes back both files, as half a rename would leave a deck
    // that does not run.
    let undone = super::super::undo_netlist_edit(
        &mut harness.model,
        &mut harness.state.netlist,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .expect("the step is taken back")
    .expect("there is a step");
    assert_eq!(
        undone,
        "Undid the rename of cell to core in amp.cir and resistor.inc."
    );
    assert_eq!(
        (
            file_text(&harness, None),
            file_text(&harness, Some(DECK_INCLUDE))
        ),
        (root, include.to_owned()),
        "one Undo takes back both files"
    );
    assert!(!super::super::can_undo_netlist_edit(&harness.state.netlist));
}

#[test]
fn a_rename_refuses_a_name_written_inside_a_string_and_names_its_line() {
    let root =
        format!("amp_tb\n{INCLUDE_INCLUDE}.param w=2u\nR1 a 0 {{w}}\n.echo \"sweeping w\"\n.end\n");
    let mut harness = deck(&root, "* models\n");
    caret_on(&mut harness, ".param", "w=");
    let mut rename = DeckRename::at_caret(
        &harness.model,
        &mut harness.state.netlist,
        harness.wb.messages(),
    )
    .expect("the parameter can be named");
    rename.replacement = "width".to_owned();
    let refusal = rename.plan().clone().expect_err("it refuses");
    assert!(
        refusal.contains("line 5") && refusal.contains("inside a string"),
        "{refusal}"
    );
}

/// The rename of the word at the caret, with its new name typed.
fn renamed_to(harness: &mut SourceHarness, after: &str, word: &str, new_name: &str) -> DeckRename {
    caret_on(harness, after, word);
    let mut rename = DeckRename::at_caret(
        &harness.model,
        &mut harness.state.netlist,
        harness.wb.messages(),
    )
    .expect("the name can be renamed");
    rename.replacement = new_name.to_owned();
    rename
}

#[test]
fn a_rename_moves_the_cards_that_sweep_print_and_start_the_name() {
    let root = format!(
        "amp_tb\n{INCLUDE_INCLUDE}.param rload=1k\nVdd in 0 1\nR1 in out 1k\nR2 out 0 {{rload}}\n\
         .step param rload list 1k 2k 5k\n.ic v(out)=0\n.nodeset out=0\n.noise v(out) Vdd dec 5 1 1k\n\
         .print ac vdb(out)\n.save out\n.meas ac out max vm(out)\n.end\n"
    );
    let mut harness = deck(&root, "* models\n");

    let mut rename = renamed_to(&mut harness, ".param", "rload", "rl");
    commit_rename(&mut harness.model, &mut harness.state.netlist, &mut rename)
        .expect("the parameter is renamed");
    let swept = root.replace("rload", "rl");
    assert_eq!(file_text(&harness, None), swept);

    let mut rename = renamed_to(&mut harness, "R2 ", "out", "vo");
    commit_rename(&mut harness.model, &mut harness.state.netlist, &mut rename)
        .expect("the node is renamed");
    assert_eq!(
        file_text(&harness, None),
        swept
            .replace("out", "vo")
            // The measurement has a name of its own.
            .replace(".meas ac vo max", ".meas ac out max")
    );
}

#[test]
fn a_rename_follows_a_parameter_written_bare_as_a_value() {
    let root = format!(
        "amp_tb\n{INCLUDE_INCLUDE}.param tstop=1u rload=1k\nV1 in 0 1\nR1 in out 1k\n\
         R2 out 0 rload\n.tran 1n tstop\n.end\n"
    );
    let mut harness = deck(&root, "* models\n");
    let mut expected = root;
    for (old, new) in [("tstop", "t_end"), ("rload", "rl")] {
        let mut rename = renamed_to(&mut harness, ".param", old, new);
        commit_rename(&mut harness.model, &mut harness.state.netlist, &mut rename)
            .expect("the parameter is renamed");
        expected = expected.replace(old, new);
        assert_eq!(file_text(&harness, None), expected);
    }
}

#[test]
fn a_rename_refuses_a_name_it_cannot_follow_on_a_card_and_names_its_line() {
    let root = format!(
        "amp_tb\n{INCLUDE_INCLUDE}.param rl=1k\n.subckt cell a b\nR1 a mid 1k\nR2 mid b 1k\n\
         .ends cell\nV1 in 0 1\nX1 in 0 cell\nD1 in 0 dx rl\n.print tran v(x1.mid)\n.end\n"
    );
    let mut harness = deck(&root, "* models\n");
    for (after, word, line, inside) in [
        (".param", "rl", "line 10", "as a plain word"),
        ("R1 a", "mid", "line 11", "inside a longer name"),
    ] {
        let mut rename = renamed_to(&mut harness, after, word, "other");
        let refusal = rename.plan().clone().expect_err("it refuses");
        assert!(
            refusal.contains(line) && refusal.contains(inside),
            "{refusal}"
        );
    }
}

/// A device is found wherever a card names it: in a current, as the source a
/// sweep steps or an analysis takes, by the devices it couples or controls,
/// and in a quantity of it. A node of its name is another name.
#[test]
fn a_device_is_found_and_renamed_where_cards_name_it() {
    let root = format!(
        "amp_tb\n{INCLUDE_INCLUDE}V1 V1 0 1\nR1 V1 out 1k\nF1 out 0 V1 2\nL1 out a 1u\n\
         L2 a 0 1u\nK1 L1 L2 0.9\nB1 b 0 V={{2*i(V1)}}\nM1 out a 0 0 nm\n.dc V1 0 5 1\n\
         .tf v(out) V1\n.noise v(V1) V1 dec 5 1 1k\n.print tran i(V1) v(V1)\n\
         .save @m1[id] i(L1)\n.end\n"
    );
    let mut harness = deck(&root, ".model nm nmos\n");
    let mut expected = root.clone();
    for (after, old, new, renamed) in [
        (
            "V1 V1",
            "V1",
            "Vin",
            &[
                ("V1 V1 0", "Vin V1 0"),
                ("0 V1 2", "0 Vin 2"),
                ("i(V1)", "i(Vin)"),
                (".dc V1", ".dc Vin"),
                (") V1", ") Vin"),
            ][..],
        ),
        (
            "L1 out",
            "L1",
            "Lp",
            &[("L1 out", "Lp out"), ("K1 L1", "K1 Lp"), ("i(L1)", "i(Lp)")][..],
        ),
        (
            "M1 out",
            "M1",
            "Mn",
            &[("M1 out", "Mn out"), ("@m1[", "@Mn[")][..],
        ),
    ] {
        let mut rename = renamed_to(&mut harness, after, old, new);
        commit_rename(&mut harness.model, &mut harness.state.netlist, &mut rename)
            .unwrap_or_else(|refusal| panic!("{old} is renamed: {refusal}"));
        for (before, now) in renamed {
            expected = expected.replace(before, now);
        }
        assert_eq!(file_text(&harness, None), expected);
    }

    // From where it is read as from its own line.
    caret_on(&mut harness, ".dc", "Vin");
    let messages = harness.wb.messages();
    let caret = name_at_caret(&harness.model, &mut harness.state.netlist, messages)
        .expect("a device under the caret");
    let lines = reference_rows(&caret, messages)
        .iter()
        .map(|row| row.line)
        .collect::<Vec<_>>();
    assert_eq!(lines, [3, 5, 9, 11, 12, 13, 14]);
}

/// A device keeps the letter that says what it is, takes no name another
/// device has, and is not renamed where a longer name starts with it.
#[test]
fn a_device_rename_that_changes_the_circuit_is_refused() {
    let root = format!(
        "amp_tb\n{INCLUDE_INCLUDE}.subckt cell a b\nR1 a mid 1k\nR2 mid b 1k\n.ends cell\n\
         V1 in 0 1\nX1 in 0 cell\nR3 in 0 1k\nR4 in 0 1k\n.print tran v(x1.mid) i(x1.r2)\n\
         .save v1#branch\n.end\n"
    );
    let mut harness = deck(&root, "* models\n");
    for (after, word, new_name, whys) in [
        ("R3 in", "R3", "C3", &["must start with R"][..]),
        ("R3 in", "R3", "r4", &["already a device", "line 10"][..]),
        (
            "X1 in",
            "X1",
            "Xa",
            &["line 11", "inside a longer name"][..],
        ),
        (
            "R2 mid",
            "R2",
            "Rb",
            &["line 11", "inside a longer name"][..],
        ),
        (
            "V1 in",
            "V1",
            "Vin",
            &["line 12", "inside a longer name"][..],
        ),
    ] {
        let refusal = renamed_to(&mut harness, after, word, new_name)
            .plan()
            .clone()
            .err()
            .unwrap_or_else(|| panic!("{word} was renamed to {new_name}"));
        for why in whys {
            assert!(refusal.contains(why), "{new_name}: {refusal}");
        }
    }
    let plan = renamed_to(&mut harness, "R1 a", "R1", "Ra").plan().clone();
    assert!(plan.is_ok(), "{plan:?}");
}

/// A new name that would change the circuit is refused: a node renamed to
/// ground is joined to it, an expression reads `r-load` as `r` minus `load`,
/// and a constant, a quantity or a function of the simulator's stays its own.
#[test]
fn a_rename_to_a_name_that_means_something_else_is_refused() {
    let root = format!(
        "amp_tb\n{INCLUDE_INCLUDE}.param rload=1k\n.func gain(x) {{x*2}}\nV1 in 0 1\n\
         R1 in mid {{gain(rload)}}\nR2 mid 0 1k\n.end\n"
    );
    let mut harness = deck(&root, "* models\n");
    for (after, word, names, why) in [
        (
            "R1 in",
            "mid",
            &["0", "gnd", "GND!", "ground"][..],
            "shorted",
        ),
        (
            ".param",
            "rload",
            &["r-load", "r/2", "a:b"][..],
            "as one name",
        ),
        (
            ".param",
            "rload",
            &["time", "temper", "pi", "freq"][..],
            "a meaning of its own",
        ),
        (
            ".func",
            "gain",
            &["sin", "limit", "max"][..],
            "a meaning of its own",
        ),
    ] {
        for new_name in names {
            let mut rename = renamed_to(&mut harness, after, word, new_name);
            let refusal = rename
                .plan()
                .clone()
                .err()
                .unwrap_or_else(|| panic!("{word} was renamed to {new_name}"));
            assert!(refusal.contains(why), "{new_name}: {refusal}");
        }
    }
    for (after, word, new_name) in [
        ("R1 in", "mid", "mid-1"),
        (".param", "rload", "r_load"),
        (".func", "gain", "gain2"),
    ] {
        let plan = renamed_to(&mut harness, after, word, new_name)
            .plan()
            .clone();
        assert!(plan.is_ok(), "{new_name}: {plan:?}");
    }
}

#[test]
fn a_rename_to_a_name_a_reader_already_sees_is_refused() {
    let root = format!(
        "amp_tb\n{INCLUDE_INCLUDE}.param w=1\n.param l=2\nR1 a 0 {{w*l}}\n\
         .subckt cell a b\n.param k=3\nR2 a b {{w*k}}\n.ends cell\n.end\n"
    );
    let mut harness = deck(&root, "* models\n");
    caret_on(&mut harness, ".param w", "w=");
    let mut rename = DeckRename::at_caret(
        &harness.model,
        &mut harness.state.netlist,
        harness.wb.messages(),
    )
    .expect("the parameter can be named");

    rename.replacement = "l".to_owned();
    let refusal = rename.plan().clone().expect_err("l is defined");
    assert!(refusal.contains("line 4"), "{refusal}");

    // `k` is not defined where `w` is, but a read of `w` inside the
    // subcircuit would bind the subcircuit's own `k`.
    rename.replacement = "k".to_owned();
    let refusal = rename.plan().clone().expect_err("k shadows");
    assert!(refusal.contains("line 7"), "{refusal}");

    rename.replacement = "width".to_owned();
    assert!(rename.plan().is_ok());
}

/// The rows and the renamed text of a name written many times, the last on a
/// line with letters of two bytes before it.
#[test]
fn the_places_of_a_name_written_often_are_each_at_their_line() {
    let cards = (1..=300)
        .map(|at| format!("R{at} vdd n{at} 1k\n"))
        .collect::<String>();
    let root = format!("amp_tb\n{INCLUDE_INCLUDE}{cards}* r\u{e9}sum\u{e9}\nVdd vdd 0 1\n.end\n");
    let mut harness = deck(&root, "* models\n");
    caret_on(&mut harness, "R7 ", "vdd");
    let messages = harness.wb.messages();
    let caret = name_at_caret(&harness.model, &mut harness.state.netlist, messages)
        .expect("a node under the caret");
    let rows = reference_rows(&caret, messages);
    assert_eq!(rows.len(), 301);
    let lines = root.lines().collect::<Vec<_>>();
    for row in &rows {
        assert_eq!(row.text, lines[row.line - 1], "line {}", row.line);
        let before = row.text.find("vdd").expect("the node") + 1;
        assert_eq!(row.column, before, "line {}", row.line);
    }

    let mut rename = renamed_to(&mut harness, "R7 ", "vdd", "supply");
    commit_rename(&mut harness.model, &mut harness.state.netlist, &mut rename)
        .expect("the node is renamed");
    assert_eq!(file_text(&harness, None), root.replace("vdd", "supply"));
}
