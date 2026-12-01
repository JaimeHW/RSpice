//! Compare: every setting two tests set differently, side by side in one
//! table grouped by the page it is set on. Settings both tests set alike are
//! not listed, and no difference is left out.
//!
//! A setting is named the way its page names it where the page has a name
//! for it: an analysis by the name it shows under, a variable, an output or
//! a model library by its own name. Everything else a test holds is read
//! field by field, so a setting added to a page later is compared without
//! this file learning of it. Identities and revisions are not settings: two
//! tests always differ there.

use std::collections::HashMap;

use egui::Ui;
use serde_json::Value;

use crate::product::SimulationPlanId;
use crate::state::SimulationPlanPayload;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, Group, TABLE_EDGE_INSET, TextRun, fitted_standard_width,
};
use crate::ui::widgets::{DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize, select};
use crate::workbench::app_state::{Model, SimulationPlanImportDocument};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::state::{CompareTestsDraft, SimulationWorkflowDialog};

#[cfg(test)]
mod tests;

/// The pages a difference is grouped under, in the order a test is set up.
pub(crate) const GROUPS: [&str; 6] = [
    "Analyses",
    "Variables",
    "Outputs",
    "Corners & sweeps",
    "Models",
    "Options",
];

/// One setting the two tests set differently: what each sets it to, or
/// nothing where a test does not have it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Difference {
    /// Which of [`GROUPS`] it is set on.
    pub(crate) group: usize,
    pub(crate) setting: String,
    pub(crate) first: Option<String>,
    pub(crate) second: Option<String>,
}

/// One thing a page lists: its name, what its row says, and its other
/// settings by name.
struct Record {
    key: String,
    main: String,
    details: Vec<(String, String)>,
}

impl Record {
    /// A setting with one value and nothing under it.
    fn plain(key: impl Into<String>, main: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            main: main.into(),
            details: Vec::new(),
        }
    }
}

/// One test's setup as Compare reads it.
struct Setup {
    document: SimulationPlanImportDocument,
    payload: SimulationPlanPayload,
}

fn setup_of(model: &Model, id: SimulationPlanId) -> Result<Setup, String> {
    let document = model
        .sim_setup
        .export_plan(id)
        .map_err(|error| error.to_string())?;
    let mut payload = model
        .workspace
        .content
        .plan_data(id)
        .cloned()
        .unwrap_or_default();
    // Each test's variables as its runs read them, the shared ones among them.
    payload.design_variables = model.variables_of_test(id).into_variables();
    Ok(Setup { document, payload })
}

/// Every setting the tests `first` and `second` set differently, grouped
/// by page in [`GROUPS`] order and, within a page, in the first test's
/// order with what only the second has after it.
pub(crate) fn test_differences(
    model: &Model,
    first: SimulationPlanId,
    second: SimulationPlanId,
) -> Result<Vec<Difference>, String> {
    let first = setup_of(model, first)?;
    let second = setup_of(model, second)?;
    let pages = [
        (analyses(&first), analyses(&second)),
        (variables(&first.payload), variables(&second.payload)),
        (outputs(&first.payload), outputs(&second.payload)),
        (sweeps(&first.document), sweeps(&second.document)),
        (models(&first.document), models(&second.document)),
        (options(&first.document), options(&second.document)),
    ];
    let mut differences = Vec::new();
    for (group, (left, right)) in pages.into_iter().enumerate() {
        differ(group, &left, &right, &mut differences);
    }
    Ok(differences)
}

/// The differences between two pages' records: a record only one test has
/// is one row; a record both have differs by its row and each setting
/// under it.
fn differ(group: usize, first: &[Record], second: &[Record], into: &mut Vec<Difference>) {
    let mut push = |setting: String, first: Option<&str>, second: Option<&str>| {
        into.push(Difference {
            group,
            setting,
            first: first.map(str::to_owned),
            second: second.map(str::to_owned),
        });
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
        if record.main != other.main {
            push(record.key.clone(), Some(&record.main), Some(&other.main));
        }
        let other_details = other
            .details
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect::<HashMap<_, _>>();
        for (name, value) in &record.details {
            let other_value = other_details.get(name.as_str()).copied();
            if other_value != Some(value.as_str()) {
                push(detail_name(&record.key, name), Some(value), other_value);
            }
        }
        for (name, value) in &other.details {
            if !record.details.iter().any(|(mine, _)| mine == name) {
                push(detail_name(&record.key, name), None, Some(value));
            }
        }
    }
    let mine = first
        .iter()
        .map(|record| record.key.as_str())
        .collect::<std::collections::HashSet<_>>();
    for other in second {
        if !mine.contains(other.key.as_str()) {
            push(other.key.clone(), None, Some(&other.main));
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
            let base = name(item);
            let count = seen.entry(base.clone()).or_default();
            *count += 1;
            let key = if *count == 1 {
                base
            } else {
                format!("{base} ({count})")
            };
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
            }
        })
        .collect()
}

fn analyses(setup: &Setup) -> Vec<Record> {
    let reference = setup.document.reference_pvt.temperature_celsius;
    let instances = setup.document.analysis_plan.instances();
    let mut seen = HashMap::<String, usize>::new();
    instances
        .iter()
        .map(|instance| {
            let base = instance.display_name().to_owned();
            let count = seen.entry(base.clone()).or_default();
            *count += 1;
            let key = if *count == 1 {
                base
            } else {
                format!("{base} ({count})")
            };
            let main = super::analysis_settings_runs(instance.draft(), reference)
                .iter()
                .map(TextRun::text)
                .collect::<String>();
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
            Record { key, main, details }
        })
        .collect()
}

fn variables(payload: &SimulationPlanPayload) -> Vec<Record> {
    named_records(
        &payload.design_variables,
        |variable| variable.name.clone(),
        |variable| variable.expression.clone(),
        &["name", "expression"],
    )
}

fn outputs(payload: &SimulationPlanPayload) -> Vec<Record> {
    let mut records = named_records(
        &payload.saved_outputs,
        |output| output.name.clone(),
        |output| output.source_expression.clone(),
        &["name", "source_expression"],
    );
    records.extend(named_records(
        &payload.capture_groups,
        |group| format!("Saving group {}", group.name),
        |group| {
            match group.save {
                Some(true) => "saved",
                Some(false) => "not saved",
                None => "as each output says",
            }
            .to_owned()
        },
        &["name", "save"],
    ));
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

fn sweeps(document: &SimulationPlanImportDocument) -> Vec<Record> {
    let mut records = vec![
        Record::plain(
            "Reference process",
            format!("{:?}", document.reference_pvt.process),
        ),
        Record::plain(
            "Reference temperature",
            format!("{} °C", document.reference_pvt.temperature_celsius),
        ),
    ];
    records.extend(plain_records("", &document.run_set));
    records
}

fn models(document: &SimulationPlanImportDocument) -> Vec<Record> {
    let mut records = named_records(
        &document.model_bindings,
        |binding| binding.library_name.clone(),
        |binding| {
            binding
                .selected_corner
                .clone()
                .map_or_else(|| "bound".to_owned(), |corner| format!("section {corner}"))
        },
        &["library_name", "selected_corner"],
    );
    records.extend(plain_records(
        "Design configuration",
        &document.design_configuration,
    ));
    records
}

fn options(document: &SimulationPlanImportDocument) -> Vec<Record> {
    let mut records = plain_records("", &document.options);
    records.extend(plain_records("Saving", &document.save_policy));
    records.extend(plain_records("Safe operating area", &document.soa_checks));
    records
}

/// Open Compare on `first` beside the test after it in the list, or the
/// one before when it is the last.
pub(crate) fn open_compare(cx: &mut Cx<'_, SimulateFeature>, first: SimulationPlanId) {
    let order = cx.model.sim_setup.plan_order();
    let at = order.iter().position(|id| *id == first).unwrap_or_default();
    let second = order
        .get(at + 1)
        .or_else(|| at.checked_sub(1).and_then(|before| order.get(before)))
        .copied()
        .unwrap_or(first);
    cx.state.simulation_workflow =
        Some(SimulationWorkflowDialog::CompareTests(CompareTestsDraft {
            first,
            second,
        }));
}

/// The Compare dialog over `draft`.
pub(crate) fn compare_dialog(
    ctx: &egui::Context,
    cx: &mut Cx<'_, SimulateFeature>,
    mut draft: CompareTestsDraft,
) {
    let order = cx.model.sim_setup.plan_order();
    let names = order
        .iter()
        .map(|id| {
            cx.model
                .sim_setup
                .plan_name(*id)
                .map_or_else(String::new, ToString::to_string)
        })
        .collect::<Vec<_>>();
    let name_of = |id: SimulationPlanId| {
        order
            .iter()
            .position(|other| *other == id)
            .map(|at| names[at].clone())
    };
    let (Some(first_name), Some(second_name)) = (name_of(draft.first), name_of(draft.second))
    else {
        cx.state.simulation_workflow = None;
        return;
    };
    let compared = test_differences(cx.model, draft.first, draft.second);
    // The table runs edge to edge under the band of pickers; the header's
    // close control and Escape dismiss it.
    let choice = Dialog::new("Compare tests", "Close")
        .size(DialogSize::SimulationWorkflow)
        .hint("Settings that match are not listed.")
        .flush_body()
        .overlay_scrollbar()
        .note_only_footer()
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            inset(ui, |ui| {
                // Each picker as wide as the longest test name with room for
                // its arrow; the two never more than share the band.
                let font = egui::TextStyle::Body.resolve(ui.style());
                let widest = names
                    .iter()
                    .map(|name| {
                        ui.painter()
                            .layout_no_wrap(name.clone(), font.clone(), egui::Color32::WHITE)
                            .size()
                            .x
                    })
                    .fold(0.0_f32, f32::max);
                let width = (widest + PICKER_ROOM).clamp(120.0, ui.available_width() / 2.5);
                ui.label(egui::RichText::new("Compare").weak());
                if let Some(at) = select(
                    ui,
                    "simulate.compare.first",
                    "First test",
                    &first_name,
                    &names,
                    width,
                ) {
                    draft.first = order[at];
                }
                ui.label(egui::RichText::new("with").weak());
                if let Some(at) = select(
                    ui,
                    "simulate.compare.second",
                    "Second test",
                    &second_name,
                    &names,
                    width,
                ) {
                    draft.second = order[at];
                }
            });
            match &compared {
                Ok(differences) => {
                    differences_table(ui, differences, (&first_name, &second_name));
                }
                Err(error) => inset(ui, |ui| {
                    ui.label(error.as_str());
                }),
            }
        });
    cx.state.simulation_workflow = match choice {
        DialogChoice::Primary | DialogChoice::Ghost | DialogChoice::Cancelled => None,
        DialogChoice::None | DialogChoice::Secondary => {
            Some(SimulationWorkflowDialog::CompareTests(draft))
        }
    };
}

/// What a picker needs beside its value's words: its padding and its arrow.
const PICKER_ROOM: f32 = 48.0;

/// `body` in a row on the dialog's inset, as its title and footer sit.
fn inset(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let edge = DIALOG_BODY_INSET as i8;
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(edge, edge))
        .show(ui, |ui| {
            ui.horizontal(body);
        });
}

/// The differences in one table, a band per page that has any.
fn differences_table(ui: &mut Ui, differences: &[Difference], (first, second): (&str, &str)) {
    if differences.is_empty() {
        inset(ui, |ui| {
            ui.label("The two tests set everything alike.");
        });
        return;
    }
    let value = |value: &Option<String>| {
        value
            .as_deref()
            .map_or_else(|| Cell::faint("Not in this test"), Cell::text)
    };
    let rows = differences
        .iter()
        .map(|difference| {
            [
                Cell::text(difference.setting.as_str()),
                value(&difference.first),
                value(&difference.second),
            ]
        })
        .collect::<Vec<_>>();
    // Each column as wide as what it holds; the second test's takes the rest.
    // The first column's words keep the table's edge inset from its side,
    // which is wider than the cell padding a fitted width allows for.
    let inset_extra = TABLE_EDGE_INSET - CELL_PAD;
    let fitted = |head: &str, column: usize| {
        fitted_standard_width(ui, head, rows.iter().map(|row| &row[column]))
    };
    let columns = [
        Column::words("Setting", fitted("Setting", 0) + inset_extra),
        Column::words(first, fitted(first, 1)),
        Column::name(second, fitted(second, 2)),
    ];
    let groups = GROUPS
        .iter()
        .enumerate()
        .filter_map(|(group, label)| {
            differences
                .iter()
                .position(|difference| difference.group == group)
                .map(|first_row| Group::new(*label, first_row))
        })
        .collect::<Vec<_>>();
    DataTable::new("simulate.compare.differences", &columns, differences.len())
        .groups(&groups)
        .standard_rows()
        .max_height(ui.available_height())
        .show(ui, |row| rows[row].to_vec());
}
