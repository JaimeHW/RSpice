//! The Component shelf's ranked search: what a reader typing a query gets
//! first, and what they never get at all.

use super::super::shelf::{ShelfCells, shelf_hits};
use rspice_app_state::workbench::app_state::model::Model;
use rspice_app_state::workbench::app_state::parts_index::{MatchTier, PartQuery, SearchTerms};

#[test]
fn exact_beats_a_word_prefix_beats_a_part_number() {
    let tier = |query: &str, terms: SearchTerms<'_>| {
        PartQuery::new(query).rank(&terms).map(|rank| rank.tier())
    };
    let row = SearchTerms {
        label: "Zener Diode",
        keywords: &["avalanche"],
        part_numbers: &["BZX84C5V1"],
    };
    assert_eq!(tier("zener diode", row), Some(MatchTier::Exact));
    let row = SearchTerms {
        label: "Zener Diode",
        keywords: &["avalanche"],
        part_numbers: &["BZX84C5V1"],
    };
    assert_eq!(tier("diode", row), Some(MatchTier::WordPrefix));
    let part = || SearchTerms {
        label: "",
        keywords: &[],
        part_numbers: &["D1N4148"],
    };
    assert_eq!(tier("d1n", part()), Some(MatchTier::PartNumberPrefix));
    assert_eq!(tier("4148", part()), Some(MatchTier::PartNumberSubstring));
    // Separators fold away on both sides.
    assert_eq!(tier("d-1n_4148", part()), Some(MatchTier::PartNumberPrefix));
}

/// A query of several words finds a row that answers each word in any of
/// its terms. "npn transistor" found nothing, because the query was read as
/// the one word "npntransistor".
#[test]
fn several_words_find_a_row_that_answers_each_of_them() {
    let npn = || SearchTerms {
        label: "NPN BJT",
        keywords: &["q", "bjt", "npn", "bipolar", "transistor"],
        part_numbers: &[],
    };
    let tier = |query: &str, terms: SearchTerms<'_>| {
        PartQuery::new(query).rank(&terms).map(|rank| rank.tier())
    };
    assert_eq!(tier("npn transistor", npn()), Some(MatchTier::WordPrefix));
    assert_eq!(tier("transistor npn", npn()), Some(MatchTier::WordPrefix));
    assert_eq!(tier("bipolar tr", npn()), Some(MatchTier::WordPrefix));
    assert_eq!(tier("npn diode", npn()), None, "every word must answer");
    // Words that run together still match as one word.
    assert_eq!(tier("npn bjt", npn()), Some(MatchTier::Exact));
}

/// What a reader wants a part for finds the part that does it, under
/// whatever name it has here.
#[test]
fn a_use_finds_the_part_that_does_it() {
    let model = Model::session_start();
    for (typed, parts) in [
        ("level shifter", &["Comparator"][..]),
        ("level translator", &["Comparator"]),
        ("TVS", &["Zener Diode"]),
        ("transient suppressor", &["Zener Diode", "Varistor"]),
        ("Darlington", &["NPN BJT", "PNP BJT"]),
        ("mux", &["Analog Multiplexer"]),
        ("phase noise", &["Phase-Domain VCO"]),
        ("digital filter", &["Sampled Filter"]),
    ] {
        let hits = shelf_hits(&model, typed, &ShelfCells::default());
        let found = hits
            .iter()
            .map(|hit| hit.label.as_str())
            .collect::<Vec<_>>();
        for part in parts {
            assert!(found.contains(part), "{typed:?} finds {found:?}");
        }
    }
}
