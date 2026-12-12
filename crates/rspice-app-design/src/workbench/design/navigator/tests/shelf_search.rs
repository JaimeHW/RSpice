//! The Component shelf's ranked search: what a reader typing a query gets
//! first, and what they never get at all.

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
