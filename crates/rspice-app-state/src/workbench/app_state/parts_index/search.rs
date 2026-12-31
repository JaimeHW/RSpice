//! The one search of every list of parts: the Models page, the Component
//! shelf and Choose model… read what was typed through [`PartQuery`] and
//! list what it finds best first, so a search lists the same parts in the
//! same order wherever it is typed.
//!
//! A ranked match, not a substring test. Text is folded to lowercase
//! letters and digits, so `op amp`, `opamp` and `Op-Amp` are one word, and
//! words match only from where one starts: `led` finds an LED and never
//! `coupled`. A part's number is the exception, because `1N4148` is one
//! word whose middle a reader may well type; a functional part goes by a
//! label, not a number, so its name is no such exception.
//!
//! Of several words each must be answered, by anything the part says of
//! itself, and the weakest answer ranks the part. What answers, best first:
//! the whole name; a word of the name, or what kind of part it is; a piece
//! of the name; its description; the name of its file. A named device also
//! answers to the codes it is ordered by, to the other numbers it is sold
//! under and to its maker's name.
//!
//! A number with its unit (`40V`, `40 V`, `200mA`) is one word, read by the
//! engine's own number reader. It finds the parts that state that value as a
//! rating or in their description, and never one that states a longer
//! number: `40V` does not find a 140 V part.

use std::collections::HashMap;

use rspice_model_library::shipped::DeviceRecord;

use super::draft::DRAFT;
use super::{Catalog, DeviceClass, PartForm, PartRow, Rating, SourceKey, Unit};

/// What was typed to find a part.
#[derive(Debug, Clone, PartialEq)]
pub struct PartQuery {
    /// Each word typed, with a number and the unit after it as one.
    words: Vec<Word>,
    /// The words run together, when there are several: `npn bjt` is also
    /// the name `NPN BJT`.
    joined: Option<Word>,
}

/// One word typed.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    /// Folded.
    text: String,
    /// The number it is, with the unit it was given.
    number: Option<(f64, Option<Unit>)>,
}

impl Word {
    /// The value it states, when it is a number with its unit.
    fn value(&self) -> Option<(f64, Unit)> {
        let (value, unit) = self.number?;
        Some((value, unit?))
    }
}

/// How well a row answered a query; lower is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchTier {
    /// The whole name, one whole keyword, or a rating.
    Exact,
    /// The start of a word in the name or a keyword.
    WordPrefix,
    /// The start of a part number.
    PartNumberPrefix,
    /// Anywhere inside a part number.
    PartNumberSubstring,
    /// What the part says of itself.
    Description,
    /// The name of the file the part is in.
    File,
}

/// The rank one word gives a row: its tier; within it, a row whose own name
/// answered before one that only lists the word as a synonym, and a name
/// that opens with the word before one that holds it further in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct WordRank {
    tier: MatchTier,
    by_keyword: bool,
    name_trails: bool,
}

/// The rank of a row: that of the word it answers least well, then how well
/// it answers them all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MatchRank {
    weakest: WordRank,
    all: usize,
}

impl WordRank {
    const EXACT: Self = Self::new(MatchTier::Exact, false, false);

    const fn new(tier: MatchTier, by_keyword: bool, name_trails: bool) -> Self {
        Self {
            tier,
            by_keyword,
            name_trails,
        }
    }

    const fn steps(self) -> usize {
        self.tier as usize * 4 + self.by_keyword as usize * 2 + self.name_trails as usize
    }

    const fn alone(self) -> MatchRank {
        MatchRank {
            weakest: self,
            all: self.steps(),
        }
    }
}

impl MatchRank {
    /// The rank of every row while nothing is typed.
    const UNASKED: Self = WordRank::new(MatchTier::File, true, true).alone();

    #[must_use]
    pub const fn tier(self) -> MatchTier {
        self.weakest.tier
    }
}

/// The text a row of the Component shelf that is no part of the index
/// offers a query.
pub struct SearchTerms<'a> {
    pub label: &'a str,
    pub keywords: &'a [&'a str],
    pub part_numbers: &'a [&'a str],
}

/// Text folded to lowercase letters and digits, and where in it each of its
/// words starts.
#[derive(Debug, Clone)]
struct Folded {
    text: String,
    starts: Box<[usize]>,
}

impl Folded {
    /// Fold `text`. A point between two digits stays, so `2.5` is never 25.
    fn new(text: &str) -> Self {
        let mut folded = String::with_capacity(text.len());
        let mut starts = Vec::new();
        let mut at_word_start = true;
        let mut last = '\0';
        let mut characters = text.chars().peekable();
        while let Some(character) = characters.next() {
            if character.is_alphanumeric() {
                if at_word_start {
                    starts.push(folded.len());
                    at_word_start = false;
                }
                match character {
                    '\u{00b5}' | '\u{03bc}' => folded.push('u'),
                    other => folded.extend(other.to_lowercase()),
                }
            } else if character == '.'
                && last.is_ascii_digit()
                && characters.peek().is_some_and(char::is_ascii_digit)
            {
                folded.push('.');
            } else {
                at_word_start = true;
            }
            last = character;
        }
        Self {
            text: folded,
            starts: starts.into(),
        }
    }

    /// Whether one of its words starts with `word`.
    fn starts_a_word(&self, word: &str) -> bool {
        self.starts
            .iter()
            .any(|start| self.text[*start..].starts_with(word))
    }

    /// Whether it holds `word` anywhere. A number with its unit is never a
    /// piece of a longer number: `40v` is not in `140v`, nor `5v` in `5v1`.
    fn holds(&self, word: &Word) -> bool {
        let in_number = |character: char| character.is_ascii_digit() || character == '.';
        self.text.match_indices(&word.text).any(|(at, found)| {
            word.value().is_none()
                || (!self.text[..at].ends_with(in_number)
                    && !self.text[at + found.len()..].starts_with(in_number))
        })
    }
}

impl PartQuery {
    #[must_use]
    pub fn new(typed: &str) -> Self {
        let mut words = Vec::new();
        let mut typed = typed.split_whitespace().peekable();
        while let Some(word) = typed.next() {
            let mut number = read_number(word);
            let mut text = word.to_owned();
            if let Some((_, None)) = number
                && let Some(unit) = typed.peek()
                && let Some(value @ (_, Some(_))) = read_number(&format!("{word}{unit}"))
            {
                number = Some(value);
                text.push_str(unit);
                typed.next();
            }
            let text = Folded::new(&text).text;
            if !text.is_empty() {
                words.push(Word { text, number });
            }
        }
        let joined = (words.len() > 1).then(|| Word {
            text: words.iter().map(|word| word.text.as_str()).collect(),
            number: None,
        });
        Self { words, joined }
    }

    /// Whether nothing that can be searched for was typed, which finds
    /// everything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// How a row of the Component shelf that is no part of the index
    /// answers, or `None` when it does not.
    #[must_use]
    pub fn rank(&self, terms: &SearchTerms<'_>) -> Option<MatchRank> {
        if self.is_empty() {
            return Some(MatchRank::UNASKED);
        }
        let label = Folded::new(terms.label);
        let keywords = terms
            .keywords
            .iter()
            .map(|keyword| Folded::new(keyword))
            .collect::<Vec<_>>();
        let numbers = terms
            .part_numbers
            .iter()
            .map(|number| Folded::new(number))
            .collect::<Vec<_>>();
        let rank = |word: &Word| {
            let trails = !label.text.starts_with(&word.text);
            let worded = std::iter::once((&label, false))
                .chain(keywords.iter().map(|keyword| (keyword, true)))
                .filter_map(|(term, by_keyword)| {
                    Some(WordRank::new(
                        worded_tier(&word.text, term)?,
                        by_keyword,
                        trails,
                    ))
                });
            let numbered = numbers.iter().filter_map(|number| {
                let tier = if number.text.starts_with(&word.text) {
                    MatchTier::PartNumberPrefix
                } else if number.text.contains(&word.text) {
                    MatchTier::PartNumberSubstring
                } else {
                    return None;
                };
                Some(WordRank::new(tier, true, trails))
            });
            worded.chain(numbered).min()
        };
        self.as_one(rank)
            .or_else(|| self.each_word(|_, word| rank(word)))
    }

    /// The rank of a row that answers the whole query as one word.
    fn as_one(&self, rank: impl Fn(&Word) -> Option<WordRank>) -> Option<MatchRank> {
        self.joined
            .as_ref()
            .or_else(|| self.words.first())
            .and_then(rank)
            .map(WordRank::alone)
    }

    /// The rank of a row that answers every word of a query of several:
    /// never better than a word prefix, since no one term answered it all.
    fn each_word(&self, rank: impl Fn(usize, &Word) -> Option<WordRank>) -> Option<MatchRank> {
        self.joined.as_ref()?;
        let mut all = 0;
        let mut weakest = WordRank::new(MatchTier::WordPrefix, false, false);
        for (at, word) in self.words.iter().enumerate() {
            let rank = rank(at, word)?;
            weakest = weakest.max(rank);
            all += rank.steps();
        }
        Some(MatchRank { weakest, all })
    }
}

/// How `term` answers `word` from where one of its words starts.
fn worded_tier(word: &str, term: &Folded) -> Option<MatchTier> {
    if term.text == word {
        return Some(MatchTier::Exact);
    }
    term.starts_a_word(word).then_some(MatchTier::WordPrefix)
}

/// The size of the number `text` is and the unit after it, if it is one, as
/// the engine reads it: `200mA` is 0.2 ampere, `1meg` a million of no unit.
/// Its sign is let go: a P-channel part's -100 V is a 100 V rating.
fn read_number(text: &str) -> Option<(f64, Option<Unit>)> {
    let text = text.trim_start_matches(['+', '-']);
    if !text.starts_with(|first: char| first.is_ascii_digit() || first == '.') {
        return None;
    }
    let text = text.to_lowercase().replace(['\u{00b5}', '\u{03bc}'], "u");
    // The engine lets go of any letters after a number, so only a scale
    // factor may stand there: `100hz` is no 100.
    let read = |number: &str| {
        let scale = number.trim_start_matches(|c: char| !c.is_alphabetic() || c == 'e');
        (scale.is_empty() || SCALES.contains(&scale))
            .then(|| rspice_core::netlist::lexer::parse_spice_value_complete(number))?
            .ok()
            .filter(|value| value.is_finite())
            .map(f64::abs)
    };
    UNITS
        .iter()
        .find_map(|(spelled, unit)| {
            Some((read(text.strip_suffix(spelled)?.trim_end())?, Some(*unit)))
        })
        .or_else(|| Some((read(&text)?, None)))
}

/// The scale factors a value is written with, in lower case.
const SCALES: &[&str] = &["t", "g", "meg", "k", "m", "u", "n", "p", "f"];

/// Every spelling of a unit that can follow a value, in lower case, a longer
/// one before the one it ends with.
const UNITS: &[(&str, Unit)] = &[
    ("volts", Unit::Volt),
    ("volt", Unit::Volt),
    ("vdc", Unit::Volt),
    ("v", Unit::Volt),
    ("amperes", Unit::Ampere),
    ("ampere", Unit::Ampere),
    ("amps", Unit::Ampere),
    ("amp", Unit::Ampere),
    ("adc", Unit::Ampere),
    ("a", Unit::Ampere),
    ("ohms", Unit::Ohm),
    ("ohm", Unit::Ohm),
    ("\u{03c9}", Unit::Ohm),
    ("c", Unit::Coulomb),
];

/// Whether two values read alike in the six figures the parts table shows.
fn alike(one: f64, other: f64) -> bool {
    (one - other).abs() <= 5.1e-6 * one.max(other)
}

/// Every value with its unit that `text` states: `NPN, 40 V, 200mA` states
/// 40 volts and 0.2 ampere.
fn values_stated(text: &str) -> Box<[(f64, Unit)]> {
    let mut values = Vec::new();
    let mut rest = text;
    let mut last = ' ';
    while let Some(first) = rest.chars().next() {
        if !first.is_ascii_digit() || last.is_alphanumeric() || last == '.' {
            last = first;
            rest = &rest[first.len_utf8()..];
            continue;
        }
        let end = |text: &str, part: fn(char) -> bool| {
            text.find(|character| !part(character))
                .unwrap_or(text.len())
        };
        let digits = end(rest, |c| c.is_ascii_digit() || c == '.');
        let (number, after) = rest.split_at(digits);
        let spaced = after.trim_start_matches(' ');
        let (unit, beyond) = spaced.split_at(end(spaced, char::is_alphabetic));
        if !beyond.starts_with(|next: char| next.is_ascii_digit())
            && let Some((value, Some(unit))) = read_number(&format!("{number}{unit}"))
        {
            values.push((value, unit));
        }
        last = '0';
        rest = after;
    }
    values.into()
}

/// What a search reads of each part of a list, folded once as the list is
/// made, so a keystroke over a foundry's tens of thousands folds nothing.
#[derive(Debug, Clone, Default)]
pub(super) struct PartsSearch {
    /// Each kind of part's words, once.
    kinds: Vec<Box<[Folded]>>,
    /// Each file's name, once.
    files: Vec<Folded>,
    /// Each part's own, in the order of the list.
    parts: Vec<PartTerms>,
}

/// A description as a search reads it: its words, and the values it states.
type Described = (Folded, Box<[(f64, Unit)]>);

/// What a search reads of one part.
#[derive(Debug, Clone)]
struct PartTerms {
    name: Folded,
    /// Whether its name is a label of words, a functional part's, which
    /// answers only from where one of them starts, and not a part's number.
    labelled: bool,
    /// The other name a design gives it, where the table shows it by its
    /// own: the module of a Verilog-A model.
    module: Option<Box<Folded>>,
    /// Its kind's words, in [`PartsSearch::kinds`].
    kind: usize,
    /// Its file's name, in [`PartsSearch::files`].
    file: usize,
    /// Its description, and the values it states.
    description: Option<Box<Described>>,
    /// Who makes the named device it is, and the numbers it is sold under.
    sold: Option<Box<Sold>>,
}

/// How a named device is sold, as a search reads it.
#[derive(Debug, Clone)]
struct Sold {
    maker: Folded,
    /// The codes it is ordered by, and the other numbers it is sold under.
    numbers: Box<[Folded]>,
}

impl Sold {
    fn of(record: &DeviceRecord) -> Self {
        Self {
            maker: Folded::new(&record.maker),
            numbers: (record.order_codes.iter())
                .chain(&record.also_sold_as)
                .map(|number| Folded::new(number))
                .collect(),
        }
    }

    /// How `word` finds the device: by a whole number it is sold under, by
    /// the start of one, or by its maker.
    fn tier(&self, word: &Word) -> Option<MatchTier> {
        if self.numbers.iter().any(|number| number.text == word.text) {
            return Some(MatchTier::Exact);
        }
        if (self.numbers.iter()).any(|number| number.text.starts_with(&word.text)) {
            return Some(MatchTier::PartNumberPrefix);
        }
        worded_tier(&word.text, &self.maker).map(|_| MatchTier::Description)
    }
}

impl PartsSearch {
    pub(super) fn of<'a>(parts: impl Iterator<Item = &'a PartRow>) -> Self {
        let mut search = Self::default();
        let mut kinds = HashMap::new();
        let mut files = HashMap::new();
        for part in parts {
            let words = (part.keywords, part.kind.as_str());
            let kind = *kinds.entry(words).or_insert_with(|| {
                search.kinds.push(kind_words(part));
                search.kinds.len() - 1
            });
            let file = *files.entry(part.source_name.as_str()).or_insert_with(|| {
                search.files.push(Folded::new(&part.source_name));
                search.files.len() - 1
            });
            let description = (!part.description.is_empty()).then(|| {
                Box::new((
                    Folded::new(&part.description),
                    values_stated(&part.description),
                ))
            });
            search.parts.push(PartTerms {
                name: Folded::new(&part.name),
                labelled: part.functional.is_some(),
                module: (part.form == PartForm::VerilogA)
                    .then(|| Box::new(Folded::new(&part.card))),
                kind,
                file,
                description,
                sold: part.record.map(|record| Box::new(Sold::of(record))),
            });
        }
        search
    }

    /// `query` asked of these parts, with what each kind of part and each
    /// file answers worked out once.
    pub(super) fn asked<'a>(&'a self, query: &'a PartQuery) -> Asked<'a> {
        let of_kinds = |word: &Word| {
            self.kinds
                .iter()
                .map(|words| {
                    words
                        .iter()
                        .filter_map(|term| worded_tier(&word.text, term))
                        .min()
                        .filter(|_| word.value().is_none())
                })
                .collect::<Vec<_>>()
        };
        Asked {
            query,
            parts: self,
            joined: query.joined.as_ref().map(of_kinds).unwrap_or_default(),
            kinds: query.words.iter().map(of_kinds).collect(),
            files: query
                .words
                .iter()
                .map(|word| self.files.iter().map(|file| file.holds(word)).collect())
                .collect(),
        }
    }
}

/// The words a reader may call parts of `part`'s kind: those its device
/// class goes by, what the table says it is, and a power MOSFET's channel
/// as a small one's type spells it.
fn kind_words(part: &PartRow) -> Box<[Folded]> {
    let channel: &[&str] = match part.class {
        DeviceClass::Mosfet if part.kind.starts_with("N-channel") => &["nmos", "nfet"],
        DeviceClass::Mosfet if part.kind.starts_with("P-channel") => &["pmos", "pfet"],
        _ => &[],
    };
    part.keywords
        .iter()
        .chain(channel)
        .copied()
        .chain([part.kind.as_str()])
        .map(Folded::new)
        .collect()
}

/// A query asked of a list of parts.
pub(super) struct Asked<'a> {
    query: &'a PartQuery,
    parts: &'a PartsSearch,
    /// What each kind of part answers the words run together, and each word.
    joined: Vec<Option<MatchTier>>,
    kinds: Vec<Vec<Option<MatchTier>>>,
    /// Whether each file's name holds each word.
    files: Vec<Vec<bool>>,
}

impl Asked<'_> {
    /// How the list's part at `at`, which is `part`, answers, or `None` when
    /// it does not.
    pub(super) fn rank(&self, at: usize, part: &PartRow) -> Option<MatchRank> {
        if self.query.is_empty() {
            return Some(MatchRank::UNASKED);
        }
        let terms = self.parts.parts.get(at)?;
        let word_rank = |of: usize, word: &Word| {
            let known = self.kinds[of][terms.kind];
            let named = terms.rank_of_name(known, word);
            if named == Some(WordRank::EXACT) {
                return named;
            }
            let rated = word
                .number
                .filter(|number| states(&part.ratings, *number))
                .map(|_| MatchTier::Exact);
            let described = terms
                .description
                .as_deref()
                .filter(|(text, values)| describes(text, values, word))
                .map(|_| MatchTier::Description);
            let filed = self.files[of][terms.file].then_some(MatchTier::File);
            let sold = terms.sold.as_deref().and_then(|sold| sold.tier(word));
            [rated, described, filed, sold]
                .into_iter()
                .flatten()
                .min()
                .map(|tier| WordRank::new(tier, true, true))
                .into_iter()
                .chain(named)
                .min()
        };
        if self.query.joined.is_none() {
            return word_rank(0, self.query.words.first()?).map(WordRank::alone);
        }
        let whole = self.query.as_one(|word| {
            let sold = (terms.sold.as_deref())
                .and_then(|sold| sold.tier(word))
                .map(|tier| WordRank::new(tier, true, true));
            terms
                .rank_of_name(self.joined[terms.kind], word)
                .into_iter()
                .chain(sold)
                .min()
        });
        whole
            .into_iter()
            .chain(self.query.each_word(word_rank))
            .min()
    }
}

impl PartTerms {
    /// The rank `word` gives the part by either of its names, or by its
    /// kind, whose words answer it in `kind`.
    fn rank_of_name(&self, kind: Option<MatchTier>, word: &Word) -> Option<WordRank> {
        let by_module = (self.module.as_deref())
            .and_then(|module| rank_of_name(module, None, word, false))
            .map(|rank| WordRank {
                by_keyword: true,
                ..rank
            });
        rank_of_name(&self.name, kind, word, self.labelled)
            .into_iter()
            .chain(by_module)
            .min()
    }
}

/// The rank `word` gives a part by its name, or by its kind, whose words
/// answer it in `kind`. A piece of the name answers unless the name is a
/// `labelled` one.
fn rank_of_name(
    name: &Folded,
    kind: Option<MatchTier>,
    word: &Word,
    labelled: bool,
) -> Option<WordRank> {
    if name.text == word.text {
        return Some(WordRank::EXACT);
    }
    let opens = name.text.starts_with(&word.text);
    let by_name = if opens {
        Some(WordRank::new(MatchTier::WordPrefix, false, false))
    } else if !name.holds(word) {
        None
    } else if name.starts_a_word(&word.text) {
        Some(WordRank::new(MatchTier::WordPrefix, false, true))
    } else if labelled {
        None
    } else {
        Some(WordRank::new(MatchTier::PartNumberSubstring, false, true))
    };
    let by_kind = kind.map(|tier| WordRank::new(tier, true, !opens));
    by_name.into_iter().chain(by_kind).min()
}

/// Whether one of `ratings` is the number typed: of its unit, or of any when
/// none was typed yet.
fn states(ratings: &[Rating], (value, unit): (f64, Option<Unit>)) -> bool {
    ratings.iter().any(|rating| {
        unit.is_none_or(|unit| unit == rating.unit) && alike(rating.value.abs(), value)
    })
}

/// Whether a description answers `word`: a number with its unit by a value
/// it states, a part's number from anywhere but inside another number, and
/// any other word from where one starts.
fn describes(text: &Folded, values: &[(f64, Unit)], word: &Word) -> bool {
    if let Some((value, unit)) = word.value() {
        return values
            .iter()
            .any(|(stated, of)| *of == unit && alike(*stated, value));
    }
    text.starts_a_word(&word.text)
        || (word.text.contains(|c: char| c.is_ascii_digit())
            && text.text.match_indices(&word.text).any(|(at, _)| {
                !word.text.starts_with(|c: char| c.is_ascii_digit())
                    || !text.text[..at].ends_with(|c: char| c.is_ascii_digit() || c == '.')
            }))
}

/// A part a search found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub rank: MatchRank,
    /// Its place in the index.
    pub place: usize,
}

impl Catalog {
    /// The parts of `scope` that `query` finds among those `keep` keeps,
    /// best first; with nothing typed, every one, in lookup order. Within a
    /// rank they come in lookup order too, the library's named devices after
    /// the rest: `ldo` means the regulator before any one device that runs
    /// on it.
    pub fn find(
        &self,
        scope: &SourceKey,
        query: &PartQuery,
        keep: impl Fn(&PartRow) -> bool,
    ) -> Vec<Found> {
        // Each list of parts a search reads, with the place of its first.
        let in_folders = self.folders.listed_files().map(|(start, file)| {
            let first = self.undefined.len() + self.parts.len();
            let (_, search) = file.searched();
            (first + start, search.asked(query))
        });
        let mut lists = in_folders.peekable();
        let (mut first, mut asked) = (0, self.search.asked(query));
        let mut found = Vec::new();
        for (place, part) in self.in_scope(scope) {
            if place == DRAFT {
                let rank = (self.draft.as_ref().filter(|_| keep(part)))
                    .and_then(|draft| draft.part.search.asked(query).rank(0, part));
                found.extend(rank.map(|rank| (Found { rank, place }, false)));
                continue;
            }
            // The parts come in order of place, as the lists do.
            while let Some(next) = lists.next_if(|(next, _)| *next <= place) {
                (first, asked) = next;
            }
            if keep(part)
                && let Some(rank) = asked.rank(place - first, part)
            {
                let device = !query.is_empty() && part.is_library_device();
                found.push((Found { rank, place }, device));
            }
        }
        found.sort_by_key(|&(found, device)| (found.rank, device));
        found.into_iter().map(|(found, _)| found).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::app_state::model::Model;

    /// The names `typed` finds in a project of these model files, in order.
    fn found(files: &[(&str, &str)], typed: &str) -> Vec<String> {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        for (name, text) in files {
            model
                .model_library_manager
                .load_library_bytes(name, text.as_bytes().to_vec(), None)
                .expect("the fixture file reads");
        }
        let index = model.parts_index();
        index
            .find(&SourceKey::All, &PartQuery::new(typed), |part| {
                part.library.is_some() && !part.is_library_device()
            })
            .into_iter()
            .filter_map(|found| Some(index.at(found.place)?.name.clone()))
            .collect()
    }

    const BIPOLARS: (&str, &str) = (
        "bipolars.lib",
        ".model a140 NPN(Is=1f Bf=100 Vceo=140 Icrating=200m)\n\
         .model b40 NPN(Is=1f Bf=100 Vceo=40 Icrating=0.2)\n\
         .model c40 PNP(Is=1f Bf=100 Vceo=-40 Icrating=2)\n\
         .model d4 NPN(Is=1f Bf=100 Vceo=4 Icrating=20m)\n",
    );

    #[test]
    fn a_rating_is_found_by_its_whole_value() {
        let found = |typed: &str| found(&[BIPOLARS], typed);
        for typed in [
            "npn 40V",
            "npn 40 V",
            "40v npn",
            "npn 0.04kV",
            "npn 40 volts",
        ] {
            assert_eq!(found(typed), ["b40"], "{typed}");
        }
        assert_eq!(
            found("40V"),
            ["b40", "c40"],
            "a PNP's -40 V is a 40 V rating"
        );
        assert_eq!(found("200mA"), ["a140", "b40"], "however the card wrote it");
        assert_eq!(found("npn 200 mA 40V"), ["b40"]);
        assert_eq!(found("0V"), [""; 0], "no piece of a longer value");
        // What is typed on the way to a value with its unit finds no less.
        assert!(found("npn 40").contains(&"b40".to_owned()));
        assert!(found("npn 200m").contains(&"b40".to_owned()));
    }

    #[test]
    fn a_description_states_values_too_and_never_a_piece_of_one() {
        let file = (
            "macros.lib",
            "* NPN driver, 2.5 A, 100 V\n.subckt first a b c\nR1 a b 1\n.ends\n\
             * Zener clamp 5V1, 40V and 250 mA\n.subckt second a b c\nR1 a b 1\n.ends\n",
        );
        let about = |typed: &str| found(&[file], typed);
        let [first, second] = ["first", "second"].map(|name| vec![name.to_owned()]);
        if about("driver").is_empty() {
            panic!("the fixture's descriptions are read: {:?}", about(""));
        }
        assert_eq!(about("100V"), first);
        assert_eq!(about("2.5A"), first);
        assert_eq!(about("0.25A"), second);
        for piece in ["5A", "0V", "5V", "25A"] {
            assert!(
                about(piece).is_empty(),
                "{piece} is a piece of a longer value"
            );
        }
        assert_eq!(about("5v1"), second);
    }

    #[test]
    fn the_part_of_the_name_typed_comes_first() {
        let files = [
            (
                "early.lib",
                ".model MMBT2N3904 NPN(Is=1f)\n.model 2N3904A NPN(Is=1f)\n",
            ),
            ("2n3904.lib", ".model helper D(Is=1f)\n"),
            (
                "late.lib",
                ".model 2N3904 NPN(Is=1f)\n.model 2N3906 PNP(Is=1f)\n",
            ),
        ];
        let found = |typed: &str| found(&files, typed);
        assert_eq!(
            found("2N3904"),
            ["2N3904", "2N3904A", "MMBT2N3904", "helper"]
        );
        assert_eq!(found("2n3904 npn"), ["2N3904", "2N3904A", "MMBT2N3904"]);
        assert_eq!(found("npn 2n39"), ["2N3904A", "2N3904", "MMBT2N3904"]);
        assert_eq!(found("pnp"), ["2N3906"]);
        assert!(found("2n3904 diodes").is_empty(), "every word must answer");
    }

    #[test]
    fn a_word_is_found_from_where_it_starts_and_a_number_from_anywhere() {
        let files = [(
            "mix.lib",
            ".model coupled_n NMOS(Level=1)\n.model D1N4148 D(Is=1f)\n\
             .model irf530 VDMOS(Vds=100 Ron=90m Qg=26n)\n",
        )];
        let found = |typed: &str| found(&files, typed);
        assert_eq!(found("4148"), ["D1N4148"]);
        assert_eq!(found("d-1n 4148"), ["D1N4148"]);
        // A power MOSFET goes by its channel as a small one does.
        assert_eq!(found("nmos 100V"), ["irf530"]);
        assert_eq!(found("90m\u{2126}"), ["irf530"]);
        assert_eq!(found("26nC"), ["irf530"]);
        assert!(found("pmos").is_empty());
    }

    /// The names of the RSpice library's named devices `typed` finds.
    fn devices(typed: &str) -> Vec<String> {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        let index = model.parts_index();
        index
            .find(
                &SourceKey::All,
                &PartQuery::new(typed),
                PartRow::is_library_device,
            )
            .into_iter()
            .filter_map(|found| Some(index.at(found.place)?.name.clone()))
            .collect()
    }

    #[test]
    fn a_named_device_is_found_by_its_number_and_by_what_it_is() {
        for typed in ["2n7002", "2N7002", "n-channel mosfet 60V", "nmos 60 V"] {
            assert_eq!(devices(typed), ["2N7002"], "{typed}");
        }
        assert_eq!(
            devices("1n4"),
            [
                "1N4001", "1N4002", "1N4003", "1N4004", "1N4005", "1N4006", "1N4007", "1N4148",
                "1N4733A"
            ]
        );
        assert_eq!(devices("diotec 1n4007"), ["1N4007"]);
        assert_eq!(devices("diotec 1n5819"), ["1N5819"]);
        assert_eq!(devices("diotec 1n5822"), ["1N5822"]);
        assert_eq!(devices("zener 5.1V"), ["1N4733A"]);
    }

    /// A device is found by a code it is ordered by and by its maker, whose
    /// name narrows a search and never widens a number to another device.
    #[test]
    fn a_named_device_is_found_by_what_it_is_ordered_by_and_by_its_maker() {
        for typed in ["1N4148TR", "1n4148-t50r", "onsemi 1N4148"] {
            assert_eq!(devices(typed), ["1N4148"], "{typed}");
        }
        assert_eq!(devices("central semiconductor"), ["1N4733A"]);
        assert_eq!(devices("central 1N4148"), [""; 0]);
    }

    /// A search never guesses: a number the library has no device of lists
    /// nothing, not a device like it. One of these that ships finds itself.
    #[test]
    fn a_number_the_library_has_no_device_of_finds_no_device() {
        for wanted in [
            "2N3904",
            "2N2222A",
            "2N2907A",
            "BC547B",
            "BC557B",
            "BD139",
            "BD140",
            "2N3055",
            "MJ2955",
            "2N5551",
            "2N5401",
            "1N4007",
            "1N4001",
            "1N914",
            "UF4007",
            "1N5819",
            "1N5822",
            "BAT54",
            "1N4728A",
            "1N4735A",
            "1N4739A",
            "1N4742A",
            "1N4744A",
            "BSS138",
            "BSS84",
            "IRF540N",
            "IRF9540N",
            "IRLZ44N",
            "AO3400A",
            "AO3401A",
            "J201",
            "2N3819",
            "2N5457",
            "LM317",
            "LM337",
            "LM7805",
            "LM7812",
            "LM7905",
            "LM7912",
            "LM1117-3.3",
            "TL431",
            "LM358",
            "TL072",
            "NE5532",
            "LM741",
            "OP07",
            "MCP6002",
            "OPA2134",
            "LMV358",
            "LM393",
            "LM311",
            "NE555",
            "TLC555",
            "12AX7",
            "2N7000",
        ] {
            let ships = rspice_core::builtin_lib::parts::named_part(wanted);
            let itself = ships.map(|part| part.name.to_owned());
            assert_eq!(devices(wanted), Vec::from_iter(itself), "{wanted}");
        }
    }
}
