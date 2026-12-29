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
//! always differ there.
//!
//! An analysis reads as one line of its settings, the line its page shows.
//! Every field of its form is compared as well, under that line: a field
//! the line does not show is listed on its own, so no difference is left
//! out, and one the line does show is not listed twice.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::design_variable::DesignVariable;
use crate::plan_model::AnalysisInstance;
use crate::plan_payload::SimulationPlanPayload;
use crate::run_set::{RunSetCompositionMode, RunSetDimensionKind};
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
            (Some(first), Some(second)) if first == second => Standing::Same,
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
}

/// The source and the stimulus a stimulus choice names, in words.
pub type StimulusNames<'a> = &'a dyn Fn(&StimulusChoice) -> (String, String);

/// A choice's source and stimulus by their identities, which no rename
/// changes: what two setups are compared by when no one reads the rows.
#[must_use]
pub fn choice_identities(choice: &StimulusChoice) -> (String, String) {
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
    let pages = |side: &SetupSide<'_>| {
        let setup = side.setup;
        [
            analyses(setup, analysis_line),
            variables(&setup.variables(), side.value),
            stimuli(&setup.payload, side.stimulus),
            outputs(&setup.payload),
            sweeps(setup),
            models(setup),
            options(setup),
        ]
    };
    let mut rows = Vec::new();
    for (group, (left, right)) in pages(first).iter().zip(pages(second).iter()).enumerate() {
        rows_of(group, left, right, all, &mut rows);
    }
    rows
}

/// Whether `first` and `second` set anything differently.
#[must_use]
pub fn differ(first: &TestSetup, second: &TestSetup) -> bool {
    !differences(first, second).is_empty()
}

/// Whether a run of `ran` computes and keeps what a run of `now` would:
/// every page but Outputs set alike, and the same Save tick on every output
/// the run held. The rest of Outputs, and the checks and limits on them, are
/// read from a run after it, so a change to them, or an output added since,
/// leaves the run as it was; a Save tick turned on an output the run held
/// does not, since a rerun would keep other signals.
///
/// Nor is the name of the cell the test simulates compared: a cell renamed
/// since the run is the same circuit, and a test that names none may
/// simulate the one the other names. Whether the two simulate one circuit is
/// for the circuits to say, which are compared beside the setups.
#[must_use]
pub fn compute_alike(ran: &TestSetup, now: &TestSetup) -> bool {
    ran.payload.runs_keep_the_same(&now.payload)
        && differences(ran, now)
            .iter()
            .all(|row| GROUPS[row.group] == "Outputs" || row.setting == SIMULATES)
}

/// The row that says which cell a test simulates.
const SIMULATES: &str = "Simulates";

/// The settings `first` and `second` set differently, with no values and
/// no analysis line to read.
fn differences(first: &TestSetup, second: &TestSetup) -> Vec<SettingRow> {
    let silent = |_: &str| None;
    let line = |_: &AnalysisInstance, _: f64| String::new();
    setting_rows(
        &SetupSide {
            setup: first,
            value: &silent,
            stimulus: &choice_identities,
        },
        &SetupSide {
            setup: second,
            value: &silent,
            stimulus: &choice_identities,
        },
        &line,
        false,
    )
}

/// One thing a page lists: its name, what its row says, and its other
/// settings by name.
struct Record {
    key: String,
    main: String,
    details: Vec<(String, String)>,
    /// Settings its row already says: compared only where the rows read
    /// alike, and listed only where they differ then.
    said: Vec<(String, String)>,
}

impl Record {
    /// A setting with one value and nothing under it.
    fn plain(key: impl Into<String>, main: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            main: main.into(),
            details: Vec::new(),
            said: Vec::new(),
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
    let mut push = |setting: String, first: Option<&str>, second: Option<&str>| {
        if all || first != second {
            into.push(SettingRow {
                group,
                setting,
                first: first.map(str::to_owned),
                second: second.map(str::to_owned),
            });
        }
    };
    let theirs = second
        .iter()
        .map(|record| (record.key.as_str(), record))
        .collect::<HashMap<_, _>>();
    for record in first {
        let Some(other) = theirs.get(record.key.as_str()) else {
            push(record.key.clone(), Some(&record.main), None);
            continue;
        };
        push(record.key.clone(), Some(&record.main), Some(&other.main));
        let other_values = other
            .details
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect::<HashMap<_, _>>();
        for (name, value) in &record.details {
            let other_value = other_values.get(name.as_str()).copied();
            push(detail_name(&record.key, name), Some(value), other_value);
        }
        for (name, value) in &other.details {
            if !record.details.iter().any(|(own, _)| own == name) {
                push(detail_name(&record.key, name), None, Some(value));
            }
        }
        if record.main == other.main {
            // What the row says reads alike; a setting under it that differs
            // all the same is one the row does not show.
            let mut quiet = Vec::new();
            rows_of_said(&record.said, &other.said, &mut quiet);
            for (name, mine, theirs) in quiet {
                push(
                    detail_name(&record.key, &name),
                    mine.as_deref(),
                    theirs.as_deref(),
                );
            }
        }
    }
    let mine = first
        .iter()
        .map(|record| record.key.as_str())
        .collect::<HashSet<_>>();
    for other in second {
        if !mine.contains(other.key.as_str()) {
            push(other.key.clone(), None, Some(&other.main));
        }
    }
}

/// The settings two records' rows say that differ, by name.
fn rows_of_said(
    mine: &[(String, String)],
    others: &[(String, String)],
    into: &mut Vec<(String, Option<String>, Option<String>)>,
) {
    let other_values = others
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect::<HashMap<_, _>>();
    for (name, value) in mine {
        let other = other_values.get(name.as_str()).copied();
        if other != Some(value.as_str()) {
            into.push((name.clone(), Some(value.clone()), other.map(str::to_owned)));
        }
    }
    for (name, value) in others {
        if !mine.iter().any(|(own, _)| own == name) {
            into.push((name.clone(), None, Some(value.clone())));
        }
    }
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

/// A value as a table cell reads it.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("none".to_owned()),
        Value::Bool(on) => Some(if *on { "on" } else { "off" }.to_owned()),
        Value::Number(number) => Some(number.to_string()),
        Value::String(text) if text.is_empty() => Some("empty".to_owned()),
        // A stored choice, `all_points`, reads as words: `all points`.
        Value::String(text)
            if text.contains('_') && text.chars().all(|c| c.is_ascii_lowercase() || c == '_') =>
        {
            Some(text.replace('_', " "))
        }
        Value::String(text) => Some(text.clone()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// `value`'s settings, each by its path of field names under `prefix`.
fn flatten(prefix: &str, value: &Value, into: &mut Vec<(String, String)>) {
    if let Some(text) = scalar(value) {
        into.push((prefix.to_owned(), text));
        return;
    }
    match value {
        Value::Object(fields) => {
            for (key, field) in fields {
                if bookkeeping(key) {
                    continue;
                }
                flatten(&detail_name(prefix, &words(key)), field, into);
            }
        }
        Value::Array(items) if items.iter().all(|item| scalar(item).is_some()) => {
            let joined = items
                .iter()
                .filter_map(scalar)
                .collect::<Vec<_>>()
                .join(", ");
            into.push((
                prefix.to_owned(),
                if joined.is_empty() {
                    "none".to_owned()
                } else {
                    joined
                },
            ));
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let label = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map_or_else(|| (index + 1).to_string(), str::to_owned);
                flatten(&detail_name(prefix, &label), item, into);
            }
        }
        _ => {}
    }
}

/// `value`'s settings under `prefix`, as plain records.
fn plain_records(prefix: &str, value: &impl serde::Serialize) -> Vec<Record> {
    let mut rows = Vec::new();
    if let Ok(value) = serde_json::to_value(value) {
        flatten(prefix, &value, &mut rows);
    }
    rows.into_iter()
        .map(|(key, main)| Record::plain(key, main))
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
/// fields under it; a name two of them share is numbered.
fn named_records<T: serde::Serialize>(
    items: &[T],
    name: impl Fn(&T) -> String,
    main: impl Fn(&T) -> String,
    shown: &[&str],
) -> Vec<Record> {
    let mut seen = HashMap::<String, usize>::new();
    items
        .iter()
        .map(|item| {
            let key = numbered(&mut seen, name(item));
            let mut details = Vec::new();
            if let Ok(Value::Object(mut fields)) = serde_json::to_value(item) {
                for field in shown {
                    fields.remove(*field);
                }
                flatten("", &Value::Object(fields), &mut details);
            }
            Record {
                key,
                main: main(item),
                details,
                said: Vec::new(),
            }
        })
        .collect()
}

fn analyses(setup: &TestSetup, line: AnalysisLine<'_>) -> Vec<Record> {
    let reference = setup.document.reference_pvt.temperature_celsius;
    let mut seen = HashMap::<String, usize>::new();
    setup
        .document
        .analysis_plan
        .instances()
        .iter()
        .map(|instance| {
            let key = numbered(&mut seen, instance.display_name().to_owned());
            let mut details = vec![(
                "enabled".to_owned(),
                if instance.enabled() { "on" } else { "off" }.to_owned(),
            )];
            if let Ok(value) = serde_json::to_value(instance.run_at()) {
                flatten("runs at", &value, &mut details);
            }
            if let Some(numeric) = instance.numeric_override()
                && let Ok(value) = serde_json::to_value(numeric)
            {
                flatten("solver", &value, &mut details);
            }
            let mut said = Vec::new();
            if let Ok(value) = serde_json::to_value(instance.draft()) {
                // The draft's fields under the analysis's own name: its kind
                // is the analysis's and goes without saying.
                flatten("", value.get("draft").unwrap_or(&value), &mut said);
            }
            Record {
                key,
                main: line(instance, reference),
                details,
                said,
            }
        })
        .collect()
}

/// The variables a test's run reads, the shared ones it does not set
/// itself among them.
fn variables(variables: &[DesignVariable], value: &dyn Fn(&str) -> Option<String>) -> Vec<Record> {
    let mut records = named_records(
        variables,
        |variable| variable.name.clone(),
        |variable| variable.expression.clone(),
        &["name", "expression"],
    );
    for (record, variable) in records.iter_mut().zip(variables) {
        if let Some(number) = value(&variable.name) {
            record.details.insert(0, ("value".to_owned(), number));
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
            Record::plain(source, stimulus)
        })
        .collect()
}

fn outputs(payload: &SimulationPlanPayload) -> Vec<Record> {
    let mut records = named_records(
        &payload.saved_outputs,
        |output| output.name.clone(),
        |output| output.source_expression.clone(),
        &["name", "source_expression"],
    );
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
        )
    }));
    records.extend(plain_records(
        "Specifications",
        &payload.specification_definitions,
    ));
    records.extend(plain_records(
        "Specification policy",
        &payload.specification_policy,
    ));
    records.extend(plain_records(
        "Regression tolerances",
        &payload.regression_tolerances,
    ));
    records.push(Record::plain(
        "Regression baseline",
        payload
            .regression_baseline_run
            .map_or_else(|| "none".to_owned(), |run| format!("Run {run}")),
    ));
    records
}

fn sweeps(setup: &TestSetup) -> Vec<Record> {
    let document = &setup.document;
    let mut records = vec![Record::plain(
        "Reference temperature",
        format!("{} °C", document.reference_pvt.temperature_celsius),
    )];
    let state = &document.run_set;
    records.push(Record::plain("Run", state.mode.label()));
    records.push(Record::plain(
        "Combination",
        match state.composition.mode {
            RunSetCompositionMode::Cartesian => "Every combination",
            RunSetCompositionMode::Zipped => "Paired",
        },
    ));
    records.push(Record::plain(
        "Points switched off",
        state.composition.excluded_points.len().to_string(),
    ));
    let mut seen = HashMap::<String, usize>::new();
    for row in &state.dimensions {
        let mut details = vec![("Kind".to_owned(), kind_word(row.kind()).to_owned())];
        let names = row.target.names_text();
        if !names.is_empty() {
            details.push((row.target.names_label().to_owned(), names));
        }
        details.push(("Values".to_owned(), row.values_text()));
        records.push(Record {
            key: numbered(&mut seen, row.name.clone()),
            main: switched(row.enabled),
            details,
            said: Vec::new(),
        });
    }
    for corner in &state.corners {
        let details = corner
            .values()
            .map(|(axis, value)| {
                let row = state
                    .dimension(axis)
                    .map_or_else(|| axis.to_owned(), |row| row.name.clone());
                (row, value.lexical.clone())
            })
            .collect();
        records.push(Record {
            key: numbered(&mut seen, format!("Corner {}", corner.name)),
            main: switched(corner.enabled),
            details,
            said: Vec::new(),
        });
    }
    records.extend(plain_records("Monte Carlo", &state.monte_carlo));
    records.extend(plain_records("Optimization", &state.optimization));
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

fn models(setup: &TestSetup) -> Vec<Record> {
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
    );
    records.push(Record::plain(
        SIMULATES,
        document.simulated_cell.as_ref().map_or_else(
            || "the project's top cell".to_owned(),
            CellViewRef::display_path,
        ),
    ));
    records.extend(plain_records(
        "Design configuration",
        &document.design_configuration,
    ));
    records
}

fn options(setup: &TestSetup) -> Vec<Record> {
    let document = &setup.document;
    let mut records = plain_records("", &document.options);
    records.extend(plain_records("Saving", &document.save_policy));
    records.extend(plain_records("Safe operating area", &document.soa_checks));
    records
}

#[cfg(test)]
mod tests;
