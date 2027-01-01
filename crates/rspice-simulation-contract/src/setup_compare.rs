//! Two setups of a test side by side: every setting, grouped by the page it
//! is set on, with what each setup sets it to.
//!
//! A setting is named the way its page names it where the page has a name
//! for it: an analysis by the name it shows under, a variable, an output or
//! a model library by its own name, and a row or a corner of Corners &
//! sweeps by its own name, switched on or off. Everything else a setup holds is read
//! field by field, so a setting added to a page later is compared without
//! this file learning of it. Identities and revisions are not settings: two
//! setups of different tests, or of one test before and after an edit,
//! always differ there. What a setting names by an identity, an analysis, an
//! output or a point, is written by its name and compared as the thing it
//! names.
//!
//! An analysis, an output, a row and a corner are matched by their identity
//! and then by their name, so one renamed since a run is the one that ran.
//! Each row says whether a run would compute other numbers for it: a name, a
//! note or a setting of a run mode the test does not use changes none.
//!
//! An analysis reads as one line of its settings, the line its page shows.
//! Every field of its form is compared as well, under that line: a field
//! the line does not show is listed on its own, so no difference is left
//! out, and one the line does show is not listed twice.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

use crate::analysis_run_at::AnalysisRunAt;
use crate::plan_model::AnalysisInstance;
use crate::plan_payload::SimulationPlanPayload;
use crate::run_set::{
    RunMode, RunSetCompositionMode, RunSetDimensionKind, RunSetState, point_key_label,
};
use crate::run_setup::TestSetup;
use rspice_design_model::cell_view::CellViewRef;
use rspice_design_model::stimulus::StimulusChoice;

/// The pages a setting is grouped under, in the order a test is set up.
pub const GROUPS: [&str; 7] = [
    "Analyses",
    "Variables",
    "Stimuli",
    "Outputs",
    "Corners & sweeps",
    "Models",
    "Options",
];

/// One setting of the two setups: what each sets it to, or nothing where a
/// setup does not have it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingRow {
    /// Which of [`GROUPS`] it is set on.
    pub group: usize,
    pub setting: String,
    pub first: Option<String>,
    pub second: Option<String>,
    /// Both setups set it, and alike: to one value, or to one thing that has
    /// been renamed between them.
    pub alike: bool,
    /// Whether a run computes or keeps something else for a difference here.
    pub computes: bool,
}

/// How a setting of the first setup stands in the second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Both set it alike.
    Same,
    /// Both set it, differently.
    Changed,
    /// Only the first has it.
    OnlyFirst,
    /// Only the second has it.
    OnlySecond,
}

impl SettingRow {
    #[must_use]
    pub fn standing(&self) -> Standing {
        match (&self.first, &self.second) {
            (Some(_), Some(_)) if self.alike => Standing::Same,
            (Some(_), Some(_)) => Standing::Changed,
            (Some(_), None) => Standing::OnlyFirst,
            (None, _) => Standing::OnlySecond,
        }
    }
}

/// A setup and how its pages read in words.
pub struct SetupSide<'a> {
    pub setup: &'a TestSetup,
    /// The number a variable comes to, by name, in the reader's digits;
    /// `None` where it comes to none or the reader is not owed it.
    pub value: &'a dyn Fn(&str) -> Option<String>,
    /// The source and the stimulus a stimulus choice names, as the reader
    /// knows them now: a choice is kept by their identities, and the names
    /// it was made under may have changed since.
    pub stimulus: StimulusNames<'a>,
    /// The name of what the project holds outside the setup, a run or a
    /// design configuration, by its identity; `None` where it holds none.
    pub outside: &'a dyn Fn(&str) -> Option<String>,
}

/// The source and the stimulus a stimulus choice names, in words.
pub type StimulusNames<'a> = &'a dyn Fn(&StimulusChoice) -> (String, String);

/// A choice's source and stimulus by their identities, which no rename
/// changes: what two setups are compared by.
fn choice_identities(choice: &StimulusChoice) -> (String, String) {
    (
        format!(
            "{}#{}",
            choice.source.cell_view.key().to_ascii_lowercase(),
            choice.source.component
        ),
        choice.stimulus.to_string(),
    )
}

/// One line of an analysis's settings, as its page shows them, given the
/// test's reference temperature.
pub type AnalysisLine<'a> = &'a dyn Fn(&AnalysisInstance, f64) -> String;

/// Every setting of `first` and `second` grouped by page in [`GROUPS`]
/// order and, within a page, in the first setup's order with what only the
/// second has after it. With `all` false, only the settings they set
/// differently.
#[must_use]
pub fn setting_rows(
    first: &SetupSide<'_>,
    second: &SetupSide<'_>,
    analysis_line: AnalysisLine<'_>,
    all: bool,
) -> Vec<SettingRow> {
    rows_between(first, second, analysis_line, all, true)
}

/// [`setting_rows`]; with `told` false no one reads the rows, and a point is
/// not written by its name.
fn rows_between(
    first: &SetupSide<'_>,
    second: &SetupSide<'_>,
    analysis_line: AnalysisLine<'_>,
    all: bool,
    told: bool,
) -> Vec<SettingRow> {
    let pages = |side: &SetupSide<'_>, names: &Names<'_>| {
        let setup = side.setup;
        [
            analyses(setup, analysis_line, names),
            variables(setup, side.value, names),
            stimuli(&setup.payload, side.stimulus),
            outputs(&setup.payload, names),
            sweeps(setup, names),
            models(setup, names),
            options(setup, names),
        ]
    };
    let left = pages(first, &Names::of(first, told));
    let right = pages(second, &Names::matched(second, first, told));
    let mut rows = Vec::new();
    for (group, (left, right)) in left.iter().zip(right.iter()).enumerate() {
        rows_of(group, left, right, all, &mut rows);
    }
    rows
}

/// Whether `first` and `second` set anything differently.
#[must_use]
pub fn differ(first: &TestSetup, second: &TestSetup) -> bool {
    !differences(first, second).is_empty()
}

/// Whether a run of `ran` computes and keeps what a run of `now` would.
///
/// Of Outputs only the block rules and the Save tick on an output the run
/// held are read before a run. The rest, and the checks and limits on them,
/// are read from a run after it, so a change to them, or an output added
/// since, leaves the run as it was; a Save tick turned on an output the run
/// held does not, since a rerun would keep other signals.
///
/// Nor is a name compared, of an analysis, a row or a corner, or a variable's
/// note; nor what the run never read: the form of an analysis switched off,
/// the values of a row or a corner switched off, and the settings of a run
/// mode that neither test runs in. An optimization does not read the rows and
/// the corners, nor is the value of a variable it tunes compared: it finds
/// that value itself, and a test given the best one is the test that ran.
///
/// Nor is the name of the cell the test simulates compared: a cell renamed
/// since the run is the same circuit, and a test that names none may
/// simulate the one the other names. Whether the two simulate one circuit is
/// for the circuits to say, which are compared beside the setups.
#[must_use]
pub fn compute_alike(ran: &TestSetup, now: &TestSetup) -> bool {
    differences(ran, now).iter().all(|row| !row.computes)
}

/// The settings `first` and `second` set differently, with no values and
/// no analysis line to read.
fn differences(first: &TestSetup, second: &TestSetup) -> Vec<SettingRow> {
    let silent = |_: &str| None;
    let line = |_: &AnalysisInstance, _: f64| String::new();
    let side = |setup| SetupSide {
        setup,
        value: &silent,
        stimulus: &choice_identities,
        outside: &silent,
    };
    rows_between(&side(first), &side(second), &line, false, false)
}

/// One value a setup holds, as its row says it.
#[derive(Debug, Clone)]
struct Held {
    text: String,
    /// What the value names, where it names something by an identity: two
    /// setups that name one thing set it alike, whatever it is called.
    thing: Option<String>,
}

impl Held {
    fn naming(text: String, thing: String) -> Self {
        Self {
            text,
            thing: Some(thing),
        }
    }

    fn alike(&self, other: &Self) -> bool {
        match (&self.thing, &other.thing) {
            (Some(mine), Some(theirs)) => mine == theirs,
            _ => self.text == other.text,
        }
    }
}

impl From<String> for Held {
    fn from(text: String) -> Self {
        Self { text, thing: None }
    }
}

impl From<&str> for Held {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// One setting under a record.
struct Detail {
    /// What it is matched on in the other setup: its name, or the identity
    /// of the row it is about, which can be renamed.
    of: String,
    name: String,
    held: Held,
    computes: bool,
}

impl Detail {
    fn new(name: impl Into<String>, held: impl Into<Held>, computes: bool) -> Self {
        let name = name.into();
        Self {
            of: name.clone(),
            name,
            held: held.into(),
            computes,
        }
    }
}

/// One thing a page lists: its name, what its row says, and its other
/// settings by name.
struct Record {
    /// What it is matched on in the other setup: the identity it goes by
    /// there, where it has one, and else its name.
    of: String,
    key: String,
    /// The name it was given, where it can be renamed and stay itself.
    name: Option<String>,
    main: Held,
    /// Whether its row, and having it at all, changes what a run computes.
    computes: bool,
    /// What its row says is a number the run searches for itself, so that
    /// alone changes nothing the run computes.
    searched: bool,
    details: Vec<Detail>,
    /// Settings its row already says: compared only where the rows read
    /// alike, and listed only where they differ then.
    said: Vec<Detail>,
}

impl Record {
    /// A setting with one value and nothing under it.
    fn plain(key: impl Into<String>, main: impl Into<Held>, computes: bool) -> Self {
        let key = key.into();
        Self {
            of: key.clone(),
            key,
            name: None,
            main: main.into(),
            computes,
            searched: false,
            details: Vec::new(),
            said: Vec::new(),
        }
    }

    /// The thing `of` under the name `name`, which its row numbers as `key`.
    fn named(of: String, key: String, name: &str) -> Self {
        Self {
            of,
            name: Some(name.to_owned()),
            ..Self::plain(key, "", true)
        }
    }
}

/// The rows of one page's records: a record only one setup has is one
/// row; a record both have is its row and each setting under it.
fn rows_of(
    group: usize,
    first: &[Record],
    second: &[Record],
    all: bool,
    into: &mut Vec<SettingRow>,
) {
    let mut push =
        |setting: String, first: Option<&Held>, second: Option<&Held>, computes: bool| {
            let alike = first
                .zip(second)
                .is_some_and(|(first, second)| first.alike(second));
            if all || !alike {
                into.push(SettingRow {
                    group,
                    setting,
                    first: first.map(|held| held.text.clone()),
                    second: second.map(|held| held.text.clone()),
                    alike,
                    computes,
                });
            }
        };
    let theirs = second
        .iter()
        .map(|record| (record.of.as_str(), record))
        .collect::<HashMap<_, _>>();
    for record in first {
        let key = &record.key;
        let Some(other) = theirs.get(record.of.as_str()) else {
            push(key.clone(), Some(&record.main), None, record.computes);
            continue;
        };
        push(
            key.clone(),
            Some(&record.main),
            Some(&other.main),
            (record.computes || other.computes) && !(record.searched && other.searched),
        );
        if let (Some(mine), Some(renamed)) = (&record.name, &other.name)
            && mine != renamed
        {
            push(
                detail_name(key, "name"),
                Some(&mine.as_str().into()),
                Some(&renamed.as_str().into()),
                false,
            );
        }
        // Where the rows read alike, a setting its row says that differs all
        // the same is one the row does not show.
        let said = record
            .main
            .alike(&other.main)
            .then(|| beside(&record.said, &other.said))
            .unwrap_or_default();
        let quiet = said.into_iter().filter(|(mine, other)| {
            !mine
                .zip(*other)
                .is_some_and(|(mine, other)| mine.held.alike(&other.held))
        });
        for (mine, other) in beside(&record.details, &other.details)
            .into_iter()
            .chain(quiet)
        {
            let both = [mine, other].into_iter().flatten();
            push(
                detail_name(key, both.clone().next().map_or("", |detail| &detail.name)),
                mine.map(|detail| &detail.held),
                other.map(|detail| &detail.held),
                both.into_iter().any(|detail| detail.computes),
            );
        }
    }
    let mine = first
        .iter()
        .map(|record| record.of.as_str())
        .collect::<HashSet<_>>();
    for other in second {
        if !mine.contains(other.of.as_str()) {
            push(other.key.clone(), None, Some(&other.main), other.computes);
        }
    }
}

/// Two records' settings side by side: the first's in its order, each beside
/// the second's, then what only the second has.
fn beside<'a>(
    mine: &'a [Detail],
    others: &'a [Detail],
) -> Vec<(Option<&'a Detail>, Option<&'a Detail>)> {
    let theirs = others
        .iter()
        .map(|detail| (detail.of.as_str(), detail))
        .collect::<HashMap<_, _>>();
    let own = mine
        .iter()
        .map(|detail| detail.of.as_str())
        .collect::<HashSet<_>>();
    mine.iter()
        .map(|detail| (Some(detail), theirs.get(detail.of.as_str()).copied()))
        .chain(
            others
                .iter()
                .filter(|detail| !own.contains(detail.of.as_str()))
                .map(|detail| (None, Some(detail))),
        )
        .collect()
}

/// Which of `first` each of `second` stands for, each an identity and a name:
/// by identity where `by_identity`, and by name among the rest, in order.
fn paired(
    first: &[(String, &str)],
    second: &[(String, &str)],
    by_identity: bool,
) -> Vec<Option<usize>> {
    let mut stands_for = vec![None; second.len()];
    let mut left = vec![true; first.len()];
    if by_identity {
        let at = first
            .iter()
            .enumerate()
            .map(|(index, (id, _))| (id.as_str(), index))
            .collect::<HashMap<_, _>>();
        for (stands, (id, _)) in stands_for.iter_mut().zip(second) {
            if let Some(index) = at.get(id.as_str()) {
                *stands = Some(*index);
                left[*index] = false;
            }
        }
    }
    let mut named = HashMap::<&str, VecDeque<usize>>::new();
    for (index, (_, name)) in first.iter().enumerate().filter(|(index, _)| left[*index]) {
        named.entry(*name).or_default().push_back(index);
    }
    for (stands, (_, name)) in stands_for.iter_mut().zip(second) {
        if stands.is_none() {
            *stands = named.get_mut(name).and_then(VecDeque::pop_front);
        }
    }
    stands_for
}

/// What the identities a setup holds read as, and what each goes by in the
/// comparison: in the second setup, the identity of what it stands for in
/// the first.
struct Names<'a> {
    run_set: &'a RunSetState,
    /// Each analysis and output by its identity: what it goes by, and its
    /// name as its row numbers it.
    things: HashMap<String, (String, String)>,
    /// What each row and corner of Corners & sweeps goes by.
    axes: HashMap<String, String>,
    outside: &'a dyn Fn(&str) -> Option<String>,
    /// Someone reads the rows.
    told: bool,
}

impl<'a> Names<'a> {
    fn of(side: &SetupSide<'a>, told: bool) -> Self {
        let mut things = HashMap::new();
        for named in [analysis_names(side.setup), output_names(side.setup)] {
            let mut seen = HashMap::new();
            things.extend(named.into_iter().map(|(id, name)| {
                let shown = numbered(&mut seen, name.to_owned());
                (id.clone(), (id, shown))
            }));
        }
        Self {
            run_set: &side.setup.document.run_set,
            things,
            axes: HashMap::new(),
            outside: side.outside,
            told,
        }
    }

    /// The names of `side`, each thing going by what it stands for in
    /// `first`. Rows and corners are numbered within a test, so their
    /// identities say nothing between two tests.
    fn matched(side: &SetupSide<'a>, first: &SetupSide<'_>, told: bool) -> Self {
        let mut names = Self::of(side, told);
        let (mine, theirs) = (side.setup, first.setup);
        for (ours, others) in [
            (analysis_names(mine), analysis_names(theirs)),
            (output_names(mine), output_names(theirs)),
        ] {
            for ((id, _), stands) in ours.iter().zip(paired(&others, &ours, true)) {
                if let (Some(index), Some((goes_by, _))) = (stands, names.things.get_mut(id)) {
                    goes_by.clone_from(&others[index].0);
                }
            }
        }
        let one_test = mine.test() == theirs.test();
        for (ours, others) in [
            (row_names(mine), row_names(theirs)),
            (corner_names(mine), corner_names(theirs)),
        ] {
            let stands_for = paired(&others, &ours, one_test);
            for ((id, _), stands) in ours.into_iter().zip(stands_for) {
                let goes_by = match stands {
                    Some(index) => others[index].0.clone(),
                    None if one_test => id.clone(),
                    None => format!("{id} of the second"),
                };
                names.axes.insert(id, goes_by);
            }
        }
        names
    }

    /// What the analysis or output `id` goes by.
    fn thing(&self, id: impl std::fmt::Display) -> String {
        let id = id.to_string();
        match self.things.get(&id) {
            Some((goes_by, _)) => goes_by.clone(),
            None => id,
        }
    }

    /// What the row or corner `id` goes by.
    fn axis<'b>(&'b self, id: &'b str) -> &'b str {
        self.axes.get(id).map_or(id, String::as_str)
    }

    /// The thing the identity `text` names, or the text where it is none.
    fn read(&self, text: &str) -> Held {
        if let Some((goes_by, name)) = self.things.get(text) {
            return Held::naming(name.clone(), goes_by.clone());
        }
        let identity = text.len() == IDENTITY_LENGTH && uuid::Uuid::parse_str(text).is_ok();
        if identity {
            let name = (self.outside)(text).unwrap_or_else(|| "deleted".to_owned());
            return Held::naming(name, text.to_owned());
        }
        text.into()
    }

    /// The points `keys` name, by their names and compared by their values.
    fn points<'b>(&self, keys: impl Iterator<Item = &'b String> + Clone) -> Held {
        let text = if self.told {
            let labels = keys
                .clone()
                .map(|key| match point_key_label(self.run_set, key) {
                    label if label.is_empty() => "the nominal point".to_owned(),
                    label => label,
                })
                .collect::<Vec<_>>();
            if labels.is_empty() {
                "none".to_owned()
            } else {
                labels.join(", ")
            }
        } else {
            String::new()
        };
        let mut things = keys
            .map(|key| crate::run_set::rekeyed_point(key, |id| self.axis(id)))
            .collect::<Vec<_>>();
        things.sort_unstable();
        Held::naming(text, things.join(" "))
    }
}

/// How long a stored identity is: thirty-two digits and four hyphens.
const IDENTITY_LENGTH: usize = 36;

fn analysis_names(setup: &TestSetup) -> Vec<(String, &str)> {
    let plan = &setup.document.analysis_plan;
    plan.instances()
        .iter()
        .map(|instance| (instance.id().to_string(), instance.display_name()))
        .collect()
}

fn output_names(setup: &TestSetup) -> Vec<(String, &str)> {
    let outputs = &setup.payload.saved_outputs;
    outputs
        .iter()
        .map(|output| (output.id.to_string(), output.name.as_str()))
        .collect()
}

fn row_names(setup: &TestSetup) -> Vec<(String, &str)> {
    let rows = &setup.document.run_set.dimensions;
    rows.iter()
        .map(|row| (row.id.clone(), row.name.as_str()))
        .collect()
}

fn corner_names(setup: &TestSetup) -> Vec<(String, &str)> {
    let corners = &setup.document.run_set.corners;
    corners
        .iter()
        .map(|corner| (corner.id.clone(), corner.name.as_str()))
        .collect()
}

fn detail_name(key: &str, name: &str) -> String {
    if key.is_empty() {
        name.to_owned()
    } else {
        format!("{key} · {name}")
    }
}

/// Keys of a stored record that are not settings: what identifies it and
/// what counts its edits.
fn bookkeeping(key: &str) -> bool {
    key == "id"
        || key == "revision"
        || key == "sequence"
        || key == "receipts"
        || key == "members"
        || key.ends_with("_id")
        || key.ends_with("_ids")
        || key.ends_with("_revision")
        || key.ends_with("digest")
}

/// A stored field's name as a setting's: its words apart.
fn words(key: &str) -> String {
    key.replace('_', " ")
}

/// A value as a table cell reads it, what it names by an identity by its
/// name.
fn scalar(value: &Value, names: &Names<'_>) -> Option<Held> {
    match value {
        Value::Null => Some("none".into()),
        Value::Bool(on) => Some(if *on { "on" } else { "off" }.into()),
        Value::Number(number) => Some(number.to_string().into()),
        Value::String(text) if text.is_empty() => Some("empty".into()),
        // A stored choice, `all_points`, reads as words: `all points`.
        Value::String(text)
            if text.contains('_') && text.chars().all(|c| c.is_ascii_lowercase() || c == '_') =>
        {
            Some(text.replace('_', " ").into())
        }
        Value::String(text) => Some(names.read(text)),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// `value`'s settings, each by its path of field names under `prefix`.
fn flatten(prefix: &str, value: &Value, names: &Names<'_>, computes: bool, into: &mut Vec<Detail>) {
    if let Some(held) = scalar(value, names) {
        into.push(Detail::new(prefix, held, computes));
        return;
    }
    match value {
        Value::Object(fields) => {
            for (key, field) in fields {
                if bookkeeping(key) {
                    continue;
                }
                flatten(
                    &detail_name(prefix, &words(key)),
                    field,
                    names,
                    computes,
                    into,
                );
            }
        }
        Value::Array(items) if items.is_empty() => {
            into.push(Detail::new(prefix, "none", computes));
        }
        Value::Array(items)
            if items
                .iter()
                .all(|item| !item.is_array() && !item.is_object()) =>
        {
            let held = items
                .iter()
                .filter_map(|item| scalar(item, names))
                .collect::<Vec<_>>();
            let joined = |of: fn(&Held) -> &str| held.iter().map(of).collect::<Vec<_>>().join(", ");
            let text = joined(|held| &held.text);
            let list = if held.iter().any(|held| held.thing.is_some()) {
                Held::naming(
                    text,
                    joined(|held| held.thing.as_deref().unwrap_or(&held.text)),
                )
            } else {
                text.into()
            };
            into.push(Detail::new(prefix, list, computes));
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let label = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map_or_else(|| (index + 1).to_string(), str::to_owned);
                flatten(&detail_name(prefix, &label), item, names, computes, into);
            }
        }
        _ => {}
    }
}

/// `value`'s settings under `prefix`, as plain records.
fn plain_records(
    prefix: &str,
    value: &impl serde::Serialize,
    names: &Names<'_>,
    computes: bool,
) -> Vec<Record> {
    let mut rows = Vec::new();
    if let Ok(value) = serde_json::to_value(value) {
        flatten(prefix, &value, names, computes, &mut rows);
    }
    rows.into_iter()
        .map(|detail| Record::plain(detail.name, detail.held, detail.computes))
        .collect()
}

/// `name`, numbered where an earlier item of the page took it.
fn numbered(seen: &mut HashMap<String, usize>, base: String) -> String {
    let count = seen.entry(base.clone()).or_default();
    *count += 1;
    if *count == 1 {
        base
    } else {
        format!("{base} ({count})")
    }
}

/// A record per named thing in `items`, its row `main` and its other
/// fields under it, each changing what a run computes where `computes` says
/// so of its stored name; a name two of them share is numbered.
fn named_records<T: serde::Serialize>(
    items: &[T],
    name: impl Fn(&T) -> String,
    main: impl Fn(&T) -> String,
    shown: &[&str],
    names: &Names<'_>,
    computes: impl Fn(&str) -> bool,
) -> Vec<Record> {
    let mut seen = HashMap::<String, usize>::new();
    items
        .iter()
        .map(|item| {
            let mut record = Record::plain(numbered(&mut seen, name(item)), main(item), true);
            if let Ok(Value::Object(fields)) = serde_json::to_value(item) {
                for (field, value) in &fields {
                    if !shown.contains(&field.as_str()) && !bookkeeping(field) {
                        flatten(
                            &words(field),
                            value,
                            names,
                            computes(field),
                            &mut record.details,
                        );
                    }
                }
            }
            record
        })
        .collect()
}

fn analyses(setup: &TestSetup, line: AnalysisLine<'_>, names: &Names<'_>) -> Vec<Record> {
    let reference = setup.document.reference_pvt.temperature_celsius;
    let mut seen = HashMap::<String, usize>::new();
    setup
        .document
        .analysis_plan
        .instances()
        .iter()
        .map(|instance| {
            let on = instance.enabled();
            let shown = instance.display_name();
            let mut record = Record::named(
                names.thing(instance.id()),
                numbered(&mut seen, shown.to_owned()),
                shown,
            );
            record.main = line(instance, reference).into();
            record.computes = on;
            let details = &mut record.details;
            details.push(Detail::new("enabled", if on { "on" } else { "off" }, on));
            details.extend(prerequisites(instance, names));
            match instance.run_at() {
                AnalysisRunAt::SelectedPoints(points) => {
                    details.push(Detail::new("runs at", names.points(points.iter()), on));
                }
                everywhere => {
                    if let Ok(value) = serde_json::to_value(everywhere) {
                        flatten("runs at", &value, names, on, details);
                    }
                }
            }
            if let Some(numeric) = instance.numeric_override()
                && let Ok(value) = serde_json::to_value(numeric)
            {
                flatten("solver", &value, names, on, details);
            }
            if let Ok(value) = serde_json::to_value(instance.draft()) {
                // The draft's fields under the analysis's own name: its kind
                // is the analysis's and goes without saying.
                let draft = value.get("draft").unwrap_or(&value);
                flatten("", draft, names, on, &mut record.said);
            }
            record
        })
        .collect()
}

/// The analyses `instance` uses, as its form lists them: what it reads, and
/// what it starts from.
fn prerequisites(instance: &AnalysisInstance, names: &Names<'_>) -> Vec<Detail> {
    let on = instance.enabled();
    let optional = instance.kind().optional_prerequisites();
    let bound = |kind| {
        instance
            .dependencies()
            .iter()
            .find(|dependency| dependency.prerequisite() == kind)
            .map(|dependency| names.read(&dependency.target().to_string()))
    };
    let mut seen = HashMap::<String, usize>::new();
    instance
        .dependencies()
        .iter()
        .filter(|dependency| !optional.contains(&dependency.prerequisite()))
        .map(|dependency| {
            let target = names.read(&dependency.target().to_string());
            Detail::new(numbered(&mut seen, "uses".to_owned()), target, on)
        })
        .chain(optional.iter().map(|kind| {
            let start = bound(*kind).unwrap_or_else(|| "Own DC solve".into());
            Detail::new("starts from", start, on)
        }))
        .collect()
}

/// The variables a test's run reads, the shared ones it does not set
/// itself among them. A variable is the circuit's by its name, so one
/// renamed is another. Only an optimization reads which may be tuned, and
/// between what, and it finds their values itself.
fn variables(
    setup: &TestSetup,
    value: &dyn Fn(&str) -> Option<String>,
    names: &Names<'_>,
) -> Vec<Record> {
    let variables = setup.variables();
    let tuned = setup.document.run_set.mode == RunMode::Optimization;
    let mut records = named_records(
        &variables,
        |variable| variable.name.clone(),
        |variable| variable.expression.clone(),
        &["name", "expression"],
        names,
        |field| match field {
            "description" => false,
            "allowed_range" | "tunable" => tuned,
            _ => true,
        },
    );
    for (record, variable) in records.iter_mut().zip(&variables) {
        record.searched = tuned && variable.tunable;
        // What it comes to follows from the expressions, its own and those
        // it reads.
        if let Some(number) = value(&variable.name) {
            record
                .details
                .insert(0, Detail::new("value", number, false));
        }
    }
    records
}

/// The stimulus the test drives each source with, each named by `names`.
fn stimuli(payload: &SimulationPlanPayload, names: StimulusNames<'_>) -> Vec<Record> {
    payload
        .stimulus_choices
        .iter()
        .map(|choice| {
            let (source, stimulus) = names(choice);
            let (of, thing) = choice_identities(choice);
            Record {
                of,
                ..Record::plain(source, Held::naming(stimulus, thing), true)
            }
        })
        .collect()
}

fn outputs(payload: &SimulationPlanPayload, names: &Names<'_>) -> Vec<Record> {
    let mut records = named_records(
        &payload.saved_outputs,
        |output| output.name.clone(),
        |output| output.source_expression.clone(),
        &["name", "source_expression"],
        names,
        |field| field == "save",
    );
    for (record, output) in records.iter_mut().zip(&payload.saved_outputs) {
        record.of = names.thing(output.id);
        record.name = Some(output.name.clone());
        record.computes = false;
    }
    records.extend(payload.save_blocks.iter().map(|rule| {
        let (key, named) = match &rule.target {
            crate::save_blocks::SaveBlockTarget::Instance(path) => ("Block", path.to_string()),
            crate::save_blocks::SaveBlockTarget::Cell(cell) => ("Cell", cell.clone()),
        };
        Record::plain(
            format!("{key} {named} when saving"),
            match rule.keep {
                crate::save_blocks::SaveBlockKeep::EveryLevel => "every level",
                crate::save_blocks::SaveBlockKeep::Skip => "skipped",
            },
            true,
        )
    }));
    records.extend(plain_records(
        "Specifications",
        &payload.specification_definitions,
        names,
        false,
    ));
    records.extend(plain_records(
        "Specification policy",
        &payload.specification_policy,
        names,
        false,
    ));
    records.extend(plain_records(
        "Regression tolerances",
        &payload.regression_tolerances,
        names,
        false,
    ));
    records.push(Record::plain(
        "Reference run",
        payload
            .regression_baseline_run
            .map_or_else(|| "none".into(), |run| names.read(&run.to_string())),
        false,
    ));
    records
}

fn sweeps(setup: &TestSetup, names: &Names<'_>) -> Vec<Record> {
    let document = &setup.document;
    let state = &document.run_set;
    let several = state.dimensions.iter().filter(|row| row.enabled).count() > 1;
    // An optimization runs at the nominal point alone.
    let swept = state.mode != RunMode::Optimization;
    let mut records = vec![
        Record::plain(
            "Reference temperature",
            format!("{} °C", document.reference_pvt.temperature_celsius),
            true,
        ),
        Record::plain("Run", state.mode.label(), true),
        Record::plain(
            "Combination",
            match state.composition.mode {
                RunSetCompositionMode::Cartesian => "Every combination",
                RunSetCompositionMode::Zipped => "Paired",
            },
            several && swept,
        ),
        Record::plain(
            "Points switched off",
            names.points(state.composition.excluded_points.iter()),
            swept,
        ),
    ];
    let mut seen = HashMap::<String, usize>::new();
    for row in &state.dimensions {
        let mut record = Record::named(
            names.axis(&row.id).to_owned(),
            numbered(&mut seen, row.name.clone()),
            &row.name,
        );
        record.main = switched(row.enabled).into();
        record.computes = row.enabled && swept;
        let mut set = |name: &str, held: String| {
            record
                .details
                .push(Detail::new(name, held, row.enabled && swept));
        };
        set("Kind", kind_word(row.kind()).to_owned());
        let named = row.target.names_text();
        if !named.is_empty() {
            set(row.target.names_label(), named);
        }
        set("Values", row.values_text());
        records.push(record);
    }
    for corner in &state.corners {
        let mut record = Record::named(
            names.axis(&corner.id).to_owned(),
            numbered(&mut seen, format!("Corner {}", corner.name)),
            &corner.name,
        );
        record.main = switched(corner.enabled).into();
        let run = corner.enabled && swept;
        record.computes = run;
        for (axis, value) in corner.values() {
            let row = state.dimension(axis);
            let on = run && row.is_some_and(|row| row.enabled);
            record.details.push(Detail {
                of: names.axis(axis).to_owned(),
                ..Detail::new(
                    row.map_or(axis, |row| row.name.as_str()),
                    value.lexical.as_str(),
                    on,
                )
            });
        }
        if let Some(sample) = &corner.sample {
            let trial = format!("trial {} of {}", sample.trial, sample.run_name);
            let drawn = serde_json::to_string(sample).unwrap_or_default();
            record
                .details
                .push(Detail::new("holds", Held::naming(trial, drawn), run));
        }
        records.push(record);
    }
    records.extend(plain_records(
        "Monte Carlo",
        &state.monte_carlo,
        names,
        state.mode == RunMode::MonteCarlo,
    ));
    records.extend(plain_records(
        "Optimization",
        &state.optimization,
        names,
        state.mode == RunMode::Optimization,
    ));
    records
}

/// A row's or a corner's switch, as the page says it.
fn switched(on: bool) -> String {
    if on { "switched on" } else { "switched off" }.to_owned()
}

/// A row's kind as the Corners & sweeps page's Kind column names it.
const fn kind_word(kind: RunSetDimensionKind) -> &'static str {
    match kind {
        RunSetDimensionKind::Temperature => "Temperature",
        RunSetDimensionKind::Supply => "Supply",
        RunSetDimensionKind::Parameter => "Variable",
        RunSetDimensionKind::Source => "Source",
        RunSetDimensionKind::InstanceParameter => "Part",
        RunSetDimensionKind::ModelSection => "Model section",
    }
}

fn models(setup: &TestSetup, names: &Names<'_>) -> Vec<Record> {
    let document = &setup.document;
    let mut records = named_records(
        &document.model_file_choices,
        |choice| choice.file.clone(),
        |choice| {
            if !choice.enabled {
                "not read".to_owned()
            } else if choice.sections.is_empty() {
                "read".to_owned()
            } else {
                format!("sections {}", choice.sections.join(", "))
            }
        },
        &["file", "enabled", "sections"],
        names,
        |_| true,
    );
    // Whether two cells are one circuit is for the circuits to say.
    records.push(Record::plain(
        "Simulates",
        document.simulated_cell.as_ref().map_or_else(
            || "the project's top cell".to_owned(),
            CellViewRef::display_path,
        ),
        false,
    ));
    records.extend(plain_records(
        "Design configuration",
        &document.design_configuration,
        names,
        true,
    ));
    records
}

fn options(setup: &TestSetup, names: &Names<'_>) -> Vec<Record> {
    let document = &setup.document;
    let mut records = plain_records("", &document.options, names, true);
    records.extend(plain_records("Saving", &document.save_policy, names, true));
    records.extend(plain_records(
        "Safe operating area",
        &document.soa_checks,
        names,
        true,
    ));
    records
}

#[cfg(test)]
mod tests;
