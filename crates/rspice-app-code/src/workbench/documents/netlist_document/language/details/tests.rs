//! Netlist details read from a deck that includes a file of models: the
//! rows each kind of card shows, the cards that use what a card defines,
//! a card continued on a `+` line, and the lines that are no card.

use std::sync::Arc;

use super::{KeptCard, kept_card};
use crate::workbench::documents::netlist_document::language::NetlistProjectIndex;
use crate::workbench::{MessageCatalog, UiTextLocale};

const DECK: &str = "deck
.include models.inc
.param rval=1k gain=2
R1 a b {rval}
D1 b 0 dmod area=2
X1 a out rc
V1 a 0 PULSE(0 1 0 1n 1n 5u 10u)
.subckt rc in out
R1 in out {rval}
C1 out 0 1n
.ends rc
* a comment
.tran 10u 5m
+ 0 1u
.end
";

const MODELS: &str = ".model dmod d is=1e-14 n=1.8\n";

fn english() -> MessageCatalog {
    MessageCatalog::new(UiTextLocale::EnglishUnitedStates)
}

fn index() -> Arc<NetlistProjectIndex> {
    Arc::new(NetlistProjectIndex::of_generated_texts(
        DECK,
        &[("models.inc", MODELS)],
    ))
}

/// Each section of what Netlist details shows of a card: its heading, its
/// rows as label and value, and what uses it.
type Described = Vec<(String, Vec<(String, String)>, Option<Vec<String>>)>;

/// What Netlist details shows of the card on `line` of `file`.
fn details(index: &Arc<NetlistProjectIndex>, file: Option<&str>, line: usize) -> Option<Described> {
    let kept = kept_card(&egui::Context::default(), index, file, line, english())?;
    Some(described(&kept))
}

fn described(kept: &KeptCard) -> Described {
    kept.sections
        .iter()
        .map(|section| {
            (
                section.heading.clone(),
                section
                    .rows
                    .iter()
                    .map(|row| (row.label.clone(), row.value.clone()))
                    .collect(),
                section.used_by.as_ref().map(|cards| {
                    cards
                        .iter()
                        .map(|card| kept.user_words(*card, english()))
                        .collect()
                }),
            )
        })
        .collect()
}

fn rows(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(label, value)| ((*label).to_owned(), (*value).to_owned()))
        .collect()
}

fn words(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

#[test]
fn a_device_lists_its_pins_its_model_where_that_is_defined_and_what_the_model_writes() {
    let index = index();
    assert_eq!(
        details(&index, None, 5),
        Some(vec![
            (
                "D1 · diode".to_owned(),
                rows(&[
                    ("anode", "b"),
                    ("cathode", "0"),
                    ("Model", "dmod"),
                    ("Defined at", "models.inc, line 1"),
                    ("area", "2"),
                ]),
                None,
            ),
            (
                "dmod · diode model".to_owned(),
                rows(&[("is", "1e-14"), ("n", "1.8")]),
                None,
            ),
        ])
    );
    assert_eq!(
        details(&index, None, 4),
        Some(vec![(
            "R1 · resistor".to_owned(),
            rows(&[("n+", "a"), ("n-", "b"), ("Value", "{rval}")]),
            None,
        )])
    );
    assert_eq!(
        details(&index, None, 7),
        Some(vec![(
            "V1 · voltage source".to_owned(),
            rows(&[
                ("n+", "a"),
                ("n-", "0"),
                ("Value", "PULSE(0 1 0 1n 1n 5u 10u)")
            ]),
            None,
        )])
    );
}

/// A part that always has a model shows the name of one nothing defines as
/// its model, and what follows it as its value.
#[test]
fn a_model_nothing_defines_is_still_the_parts_model() {
    let index = Arc::new(NetlistProjectIndex::of_generated_texts(
        "deck\nQ1 out base e nosuch 2\nM1 d g s b nmosx W=1u\nR1 a b 1k\n.end\n",
        &[],
    ));
    for (line, last) in [
        (2, &[("Model", "nosuch"), ("Value", "2")][..]),
        (3, &[("Model", "nmosx"), ("W", "1u")]),
        (4, &[("n-", "b"), ("Value", "1k")]),
    ] {
        let device = details(&index, None, line).expect("a device").remove(0).1;
        assert_eq!(device[device.len() - 2..], rows(last));
    }
}

/// The end of an A-device's port list and a port it leaves open come before
/// its model's name, and are no value of it.
#[test]
fn an_a_device_lists_its_ports_and_its_model_and_no_value() {
    let index = Arc::new(NetlistProjectIndex::of_generated_texts(
        "deck\nA1 [clk] [q0 q1] null counter\n.model counter d_cosim(simulation=\"c\")\n.end\n",
        &[],
    ));
    let device = details(&index, None, 2).expect("a device").remove(0).1;
    let labels = device.iter().map(|(label, _)| label.as_str());
    assert_eq!(
        labels.collect::<Vec<_>>(),
        ["pin 1", "pin 2", "pin 3", "Model", "Defined at"]
    );
}

#[test]
fn an_instance_of_a_subcircuit_lists_its_ports_and_where_the_subcircuit_is_defined() {
    assert_eq!(
        details(&index(), None, 6),
        Some(vec![(
            "X1 · subcircuit rc".to_owned(),
            rows(&[
                ("in", "a"),
                ("out", "out"),
                ("Defined at", "Generated netlist, line 8"),
            ]),
            None,
        )])
    );
}

#[test]
fn a_definition_lists_what_it_is_written_as_and_the_cards_that_use_it() {
    let index = index();
    assert_eq!(
        details(&index, Some("models.inc"), 1),
        Some(vec![(
            "dmod · diode model".to_owned(),
            rows(&[("is", "1e-14"), ("n", "1.8")]),
            Some(words(&["D1 · Generated netlist, line 5"])),
        )])
    );
    assert_eq!(
        details(&index, None, 3),
        Some(vec![
            (
                "rval · parameter".to_owned(),
                rows(&[("Value", "1k")]),
                Some(words(&[
                    "R1 · Generated netlist, line 4",
                    "R1 · Generated netlist, line 9",
                ])),
            ),
            (
                "gain · parameter".to_owned(),
                rows(&[("Value", "2")]),
                Some(Vec::new()),
            ),
        ])
    );
    assert_eq!(
        details(&index, None, 8),
        Some(vec![(
            "rc · subcircuit".to_owned(),
            rows(&[("Ports", "in out")]),
            Some(words(&["X1 · Generated netlist, line 6"])),
        )])
    );
}

#[test]
fn an_analysis_lists_its_fields_and_a_continuation_line_shows_the_card_it_continues() {
    let index = index();
    let tran = Some(vec![(
        ".tran · transient analysis".to_owned(),
        rows(&[
            ("Step", "10u"),
            ("Stop", "5m"),
            ("Start", "0"),
            ("Largest step", "1u"),
        ]),
        None,
    )]);
    assert_eq!(details(&index, None, 13), tran);
    assert_eq!(details(&index, None, 14), tran);
}

#[test]
fn a_comment_or_the_title_has_no_card_section() {
    let index = index();
    assert_eq!(details(&index, None, 12), None);
    assert_eq!(details(&index, None, 1), Some(Vec::new()));
}
