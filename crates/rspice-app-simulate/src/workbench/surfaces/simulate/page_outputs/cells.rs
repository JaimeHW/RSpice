//! What each row of the Outputs table says: its words, its ticks, its limit,
//! its value in the last run and, where something is wrong, its mark and
//! why.
//!
//! An output the test gained after the run is read from the run's own data,
//! as Results' Measurements page reads it, through the one path the
//! simulation state keeps for both.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use rspice_results::calculator::domain::ExpressionDomain;
use rspice_results::specification::SpecificationDefinition;
use rspice_results::verification::{CellStatus, Row as SheetRow, RowStatus, Sheet, Worst};
use rspice_simulation::output_contract::SavedOutputSemanticStatus;
use rspice_simulation_contract::saved_output::SavedOutputDisplayIntent;

use crate::product::{AnalysisInstanceId, SavedOutputId};
use crate::quantity::{QuantityPresentationPolicy, UiNumberLocale};
use crate::state::{SavedOutput, SavedOutputCompatibility, SimulationRun, SimulationState};
use crate::ui::icons::Icon;
use crate::ui::widgets::table::{Cell, SortKey, TextRun, Tone, reading_runs};
use crate::ui::widgets::{Outcome, Problem};
use crate::workbench::app_state::Model;
use crate::workbench::surfaces::verify::specification_edit::limit_spelling;

use super::{COLUMNS, Col, OutputCheck};

/// What the Analyses column says of an output read from every analysis.
pub(super) const EVERY_ANALYSIS: &str = "All";

/// What the Analyses column says of an output whose chosen analyses are all
/// gone from the test.
pub(super) const NO_ANALYSIS: &str = "None";

/// Everything a row is drawn from beyond the output itself.
pub(super) struct Facts<'a> {
    check: &'a OutputCheck,
    /// Each analysis of the test by the name it is shown by.
    labels: HashMap<AnalysisInstanceId, String>,
    /// The test's limits, by the output each limits.
    limits: HashMap<SavedOutputId, &'a SpecificationDefinition>,
    /// The last run judged, when it is this test's.
    judged: Option<(&'a Sheet, &'a SimulationRun)>,
    /// What the run gives each output, readings taken since it ran
    /// included.
    simulation: &'a SimulationState,
    digits: usize,
    /// How a limit's numbers are typed, which is how they are copied.
    locale: UiNumberLocale,
    policy: QuantityPresentationPolicy,
    wash: egui::Color32,
}

impl<'a> Facts<'a> {
    pub(super) fn of(
        model: &'a Model,
        check: &'a OutputCheck,
        locale: UiNumberLocale,
        wash: egui::Color32,
    ) -> Self {
        let labels = model
            .sim_setup
            .stable_analysis_plan()
            .map(|plan| {
                plan.instances()
                    .iter()
                    .enumerate()
                    .map(|(index, instance)| {
                        (
                            instance.id(),
                            plan.instance_list_label(index)
                                .unwrap_or_else(|| instance.display_name().to_owned()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let limits = check
            .payload
            .specification_definitions
            .iter()
            .filter_map(|definition| Some((definition.output?, definition)))
            .collect();
        let run = super::super::output_evidence::selected_plan_dataset(model);
        let judged = run
            .zip(model.simulation.verification_sheet())
            .map(|(run, sheet)| (sheet, run));
        Self {
            check,
            labels,
            limits,
            judged,
            simulation: &model.simulation,
            digits: significant_digits(model),
            locale,
            policy: model.preferences.quantity_presentation_policy(),
            wash,
        }
    }
}

/// One key for everything [`Facts`] reads, so the rows are made again only
/// when one of them changed.
pub(super) fn source_key(
    model: &Model,
    check: &std::sync::Arc<OutputCheck>,
    locale: UiNumberLocale,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (std::sync::Arc::as_ptr(check) as usize).hash(&mut hasher);
    model
        .active_plan_revision()
        .map(|(_, revision)| revision.get())
        .hash(&mut hasher);
    model.simulation.verification_revision().hash(&mut hasher);
    super::super::output_evidence::selected_plan_dataset(model)
        .map(|run| run.run_id)
        .hash(&mut hasher);
    significant_digits(model).hash(&mut hasher);
    locale.decimal_separator.hash(&mut hasher);
    let policy = model.preferences.quantity_presentation_policy();
    std::mem::discriminant(&policy.engineering_suffixes).hash(&mut hasher);
    std::mem::discriminant(&policy.decimal_separator_input).hash(&mut hasher);
    if let Ok(plan) = model.sim_setup.stable_analysis_plan() {
        for (index, instance) in plan.instances().iter().enumerate() {
            plan.instance_list_label(index)
                .unwrap_or_else(|| instance.display_name().to_owned())
                .hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn significant_digits(model: &Model) -> usize {
    usize::from(
        model
            .preferences
            .result_presentation_policy()
            .displayed_significant_digits()
            .get(),
    )
}

/// The new row's cells: only its name and expression open.
pub(super) fn new_row_cells(name: &str, expression: &str) -> Vec<Cell> {
    let mut cells = vec![Cell::empty(); COLUMNS];
    cells[Col::Name.index()] = Cell::text(name).editable();
    cells[Col::Expression.index()] = Cell::code(expression).editable();
    cells
}

/// What is wrong with a row, worst first, when anything is.
enum Wrong {
    /// The expression does not resolve against the test.
    Invalid(String),
    /// It names what the design does not have.
    Unknown(String),
    /// Its value fails its limit by `by`, at `at` when the worst point is
    /// not the nominal one.
    Fails { by: f64, at: Option<String> },
    /// The run gave its limit nothing to judge.
    NotMeasured(String),
    /// The run was cut short of deciding its limit.
    NotDecided(String),
}

pub(super) fn row_cells(output: &SavedOutput, index: usize, facts: &Facts<'_>) -> Vec<Cell> {
    let limit = facts.limits.get(&output.id).copied();
    let reading = facts
        .judged
        .and_then(|(_, run)| facts.simulation.nominal_scalar_output(run, output.id));
    let receipt = reading.as_ref().map(|reading| reading.receipt);
    let requested = limit.map_or("", |limit| limit.unit.as_str());
    let unit = if requested.is_empty() {
        receipt
            .and_then(|receipt| receipt.scalar_display_unit())
            .map_or_else(|| output.value_unit(), str::to_owned)
    } else {
        requested.to_owned()
    };
    let judged = facts.judged.and_then(|(sheet, _)| {
        let limit = limit?;
        let row = sheet
            .rows
            .iter()
            .find(|row| row.measurement.eq_ignore_ascii_case(&limit.measurement))?;
        Some((sheet, row))
    });
    let nominal = judged.and_then(|(_, row)| row.nominal.as_ref().or(row.cells.first()));
    let decided = nominal.and_then(|cell| cell.value);
    let value = decided.or_else(|| receipt.and_then(|receipt| receipt.scalar_in(requested)));
    let open = reading
        .as_ref()
        .and_then(|reading| reading.open.as_deref())
        .filter(|_| decided.is_none());
    let unmeasured = value
        .is_none()
        .then(|| {
            facts
                .judged
                .and_then(|(_, run)| unmeasured(facts.simulation, run, output))
        })
        .flatten();
    let wrong = wrong(index, facts, judged).or(unmeasured.map(Wrong::NotMeasured));

    let mut cells = vec![Cell::empty(); COLUMNS];
    cells[Col::Mark.index()] = mark_cell(wrong.as_ref());
    cells[Col::Name.index()] = Cell::text(&output.name).editable();
    cells[Col::Expression.index()] = Cell::code(&output.source_expression).editable();
    cells[Col::Analyses.index()] = Cell::text(analyses_text(&output.compatible_analyses, facts))
        .trailing(Icon::ChevronDown)
        .editable();
    let plot = output.display_intent == SavedOutputDisplayIntent::Plot;
    cells[Col::Plot.index()] = Cell::empty()
        .check(plot)
        .sort_by(SortKey::Number(f64::from(u8::from(plot))));
    cells[Col::Save.index()] = Cell::empty()
        .check(output.save)
        .sort_by(SortKey::Number(f64::from(u8::from(output.save))));
    cells[Col::Limit.index()] = limit_cell(limit, &unit, facts);
    cells[Col::Value.index()] = value.map_or_else(
        || absent_value(wrong.as_ref()),
        |value| match open {
            Some(why) => undecided_cell(value, &unit, why, facts.digits),
            None => value_cell(value, &unit, limit, nominal.map(|cell| cell.status), facts),
        },
    );
    cells[Col::Status.index()] = wrong.as_ref().map_or_else(Cell::empty, |wrong| {
        Cell::text(status_words(wrong, &unit, facts.digits))
    });
    cells
}

/// Why the run gives `output` no value or trace, in its own words and with
/// the analyses it was read from, when it says so and gives it nothing
/// anywhere else the output is read; for an output it holds nothing of, that
/// it ran no analysis the output reads.
fn unmeasured(
    simulation: &SimulationState,
    run: &SimulationRun,
    output: &SavedOutput,
) -> Option<String> {
    let receipts = simulation.nominal_output_receipts(run, output.id);
    if receipts.is_empty() {
        return unread_by_run(run, output);
    }
    let at = match simulation.output_receipts(run, output.id).len() > receipts.len() {
        true => " at the nominal point",
        false => "",
    };
    let mut reason: Option<&str> = None;
    let mut read = Vec::<&str>::new();
    for (position, receipt) in receipts {
        let crate::state::SavedOutputMaterializationStatus::Unavailable { reason: why } =
            &receipt.status
        else {
            return None;
        };
        if *reason.get_or_insert(why) != why.as_str() {
            continue;
        }
        if let Some(analysis) = run.analyses.get(position)
            && !read.contains(&analysis.label.as_str())
        {
            read.push(&analysis.label);
        }
    }
    let reason = sentence(reason?);
    Some(if read.is_empty() {
        reason
    } else {
        format!("{reason} (read from {}{at})", read.join(", "))
    })
}

/// That `run` ran no analysis `output`'s measurement reads, for an output
/// the test gained since: "bandwidth needs an AC analysis, which Run 1 did
/// not run".
fn unread_by_run(run: &SimulationRun, output: &SavedOutput) -> Option<String> {
    let domain = output.expression_domain();
    let ExpressionDomain::Only(needed) = domain else {
        return None;
    };
    (!run
        .analyses
        .iter()
        .any(|analysis| domain.reads(analysis.analysis_type)))
    .then(|| {
        format!(
            "{} needs {}, which Run {} did not run",
            output.name,
            needed.analysis_needed(),
            run.id
        )
    })
}

/// What this page reads for `output` of test `test`, said as a sentence for
/// the status bar, from the run the page shows: "It reads 95.74° on Run 1.",
/// or why that run gives it no value, in the words its Status column uses.
/// Where the page shows no run of the test, when it is read. `None` for an
/// output that reads no one number, such as a waveform.
pub(crate) fn reading_sentence(model: &Model, output: &SavedOutput, test: &str) -> Option<String> {
    let Some(run) = super::super::output_evidence::selected_plan_dataset(model) else {
        return Some(format!("It is read on the next run of {test}."));
    };
    if let Some(nominal) = model.simulation.nominal_scalar_output(run, output.id)
        && let Some(value) = nominal.receipt.value()
    {
        let unit = nominal
            .receipt
            .scalar_display_unit()
            .map_or_else(|| output.value_unit(), str::to_owned);
        let reading = reading_text(value.value(), &unit, significant_digits(model));
        return Some(match nominal.open {
            Some(why) => format!(
                "It reads {reading} on Run {}, which is not decided: {why}.",
                run.id
            ),
            None => format!("It reads {reading} on Run {}.", run.id),
        });
    }
    unmeasured(&model.simulation, run, output).map(|reason| format!("{reason}."))
}

/// The Value cell of a row the run gives no number: an em dash, saying
/// under the pointer why, where the row knows.
fn absent_value(wrong: Option<&Wrong>) -> Cell {
    match wrong {
        Some(
            Wrong::Invalid(reason)
            | Wrong::Unknown(reason)
            | Wrong::NotMeasured(reason)
            | Wrong::NotDecided(reason),
        ) => Cell::absent().hint(reason.clone()),
        Some(Wrong::Fails { .. }) | None => Cell::absent(),
    }
}

fn wrong(index: usize, facts: &Facts<'_>, judged: Option<(&Sheet, &SheetRow)>) -> Option<Wrong> {
    if let Some(SavedOutputSemanticStatus::Invalid { reason }) = facts
        .check
        .reports
        .get(index)
        .map(|report| report.semantic_status())
    {
        return Some(Wrong::Invalid(sentence(reason)));
    }
    if let Some(Some(unknown)) = facts.check.unknown.get(index) {
        return Some(Wrong::Unknown(unknown.clone()));
    }
    let (sheet, row) = judged?;
    match row.status? {
        RowStatus::Fail => {
            let worst = row.worst.as_ref()?;
            let by = worst.signed_margin?.abs();
            let at = worst_elsewhere(sheet, worst);
            Some(Wrong::Fails { by, at })
        }
        RowStatus::NotDecided => row
            .undecided
            .as_deref()
            .map(|why| Wrong::NotDecided(format!("Not decided: {why}"))),
        RowStatus::Error | RowStatus::NotMeasured => {
            let why = row
                .failure
                .as_deref()
                .map_or_else(|| "The last run gave it no value".to_owned(), sentence);
            // The value beside it is the nominal point's.
            let at = row
                .worst
                .as_ref()
                .filter(|worst| worst.value.is_none())
                .and_then(|worst| worst_elsewhere(sheet, worst));
            Some(Wrong::NotMeasured(match at {
                // First, where a cell too narrow for the reason keeps it.
                Some(at) => format!("At {at}: {why}"),
                None => why,
            }))
        }
        _ => None,
    }
}

/// Where a row's worst value was, when it was not at the nominal point: the
/// trial, or the point.
fn worst_elsewhere(sheet: &Sheet, worst: &Worst) -> Option<String> {
    let of_a_trial = worst
        .member
        .as_ref()
        .is_some_and(|member| member.trial_number().is_some());
    let elsewhere = sheet.points.len() > 1
        && worst
            .point
            .and_then(|point| sheet.points.get(point))
            .is_some_and(|point| !point.nominal);
    sheet
        .worst_at(worst)
        .filter(|label| (of_a_trial || elsewhere) && !label.is_empty())
}

/// A row's mark, alone in its leading column: the cross of a failure, the
/// warning of a name the design lacks or of a limit the run was cut short of
/// deciding, the mark of an expression that does
/// not resolve or was not measured; nothing on a good row.
fn mark_cell(wrong: Option<&Wrong>) -> Cell {
    match wrong {
        None => Cell::empty(),
        Some(Wrong::Fails { .. }) => Cell::empty()
            .outcome(Outcome::Failed)
            .hint("Fails its limit")
            .sort_by(SortKey::Status(3)),
        Some(Wrong::Unknown(reason) | Wrong::NotDecided(reason)) => {
            Cell::problem("", Problem::Warning)
                .hint(reason.clone())
                .sort_by(SortKey::Status(2))
        }
        Some(Wrong::Invalid(reason) | Wrong::NotMeasured(reason)) => {
            Cell::problem("", Problem::Failure)
                .hint(reason.clone())
                .sort_by(SortKey::Status(4))
        }
    }
}

fn status_words(wrong: &Wrong, unit: &str, digits: usize) -> String {
    match wrong {
        Wrong::Invalid(reason)
        | Wrong::Unknown(reason)
        | Wrong::NotMeasured(reason)
        | Wrong::NotDecided(reason) => reason.clone(),
        Wrong::Fails { by, at } => {
            let by = reading_text(*by, unit, digits);
            match at {
                Some(at) => format!("Fails its limit by {by} at {at}"),
                None => format!("Fails its limit by {by}"),
            }
        }
    }
}

/// The analyses cell's words: "All", the chosen analyses by name, or "None"
/// once every one chosen is gone from the test.
fn analyses_text(scope: &SavedOutputCompatibility, facts: &Facts<'_>) -> String {
    match scope {
        SavedOutputCompatibility::AllCompatibleAnalyses => EVERY_ANALYSIS.to_owned(),
        SavedOutputCompatibility::Chosen { analyses } if analyses.is_empty() => {
            NO_ANALYSIS.to_owned()
        }
        SavedOutputCompatibility::Chosen { analyses } => analyses
            .iter()
            .map(|id| {
                facts
                    .labels
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| "an analysis no longer in the test".to_owned())
            })
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// The limit as Verify writes it, its sign and unit muted, which a copied row
/// carries with every digit it has. An output with no limit has an empty cell
/// that takes one.
fn limit_cell(limit: Option<&SpecificationDefinition>, unit: &str, facts: &Facts<'_>) -> Cell {
    let Some(limit) = limit else {
        return Cell::empty().editable().sort_by(SortKey::Missing);
    };
    let key = match limit.comparison.bounds() {
        (Some(bound), _) | (None, Some(bound)) => SortKey::Number(bound),
        (None, None) => SortKey::Missing,
    };
    match rspice_results::verification::limit_text(&limit.comparison, unit) {
        Some(text) => Cell::runs(limit_runs(&text))
            .editable()
            .sort_by(key)
            .copied_as(limit_spelling(
                &limit.comparison,
                unit,
                facts.policy,
                facts.locale,
            )),
        None => Cell::empty().editable().sort_by(key),
    }
}

/// A limit's words as runs: its numbers bright and the words around them
/// muted, so `≥ 60 dB` reads as a muted `≥`, a bright `60` and a muted unit.
fn limit_runs(text: &str) -> Vec<TextRun> {
    let mut runs = Vec::new();
    let mut muted = String::new();
    for (index, word) in text.split(' ').enumerate() {
        if index > 0 {
            muted.push(' ');
        }
        let number = word
            .trim_start_matches(['-', '\u{2212}'])
            .starts_with(|letter: char| letter.is_ascii_digit());
        if number {
            if !muted.is_empty() {
                runs.push(TextRun::Muted(std::mem::take(&mut muted)));
            }
            runs.push(TextRun::Value(word.to_owned()));
        } else {
            muted.push_str(word);
        }
    }
    if !muted.is_empty() {
        runs.push(TextRun::Muted(muted));
    }
    runs
}

fn reading_text(value: f64, unit: &str, digits: usize) -> String {
    rspice_results::number_format::fmt_column_reading(value, unit, digits)
}

/// The value: its number bright and its unit muted, at the reader's digits;
/// over a meter of how much of its limit it uses where it has one, red where
/// it fails and amber where it is near.
fn value_cell(
    value: f64,
    unit: &str,
    limit: Option<&SpecificationDefinition>,
    status: Option<CellStatus>,
    facts: &Facts<'_>,
) -> Cell {
    let text = reading_text(value, unit, facts.digits);
    let runs = reading_runs(&text, unit);
    let tone = match status {
        Some(CellStatus::Fail | CellStatus::Error) => Tone::Error,
        Some(CellStatus::Near) => Tone::Caution,
        _ => Tone::Neutral,
    };
    let mut cell = match tone {
        Tone::Neutral => Cell::runs(runs),
        tone => Cell::runs(runs).toned(tone),
    }
    .sort_by(SortKey::Number(value));
    if status == Some(CellStatus::Fail) {
        cell = cell.wash(facts.wash);
    }
    if let Some(used) = limit.and_then(|limit| used_fraction(limit, value)) {
        cell = cell.meter(used, tone);
    }
    cell
}

/// The value of an output the run was cut short of, marked with the word
/// Verify says of it; `why` is under the pointer.
pub(in crate::workbench) fn undecided_cell(
    value: f64,
    unit: &str,
    why: &str,
    digits: usize,
) -> Cell {
    let text = rspice_results::cut_short::undecided(&reading_text(value, unit, digits));
    Cell::runs(reading_runs(&text, unit))
        .toned(Tone::Caution)
        .hint(rspice_results::cut_short::note(why))
        .sort_by(SortKey::Number(value))
}

/// How much of the limit in force `value` uses: its share of a ceiling, a
/// floor's share of it, or its distance from a range's middle over half the
/// range.
fn used_fraction(limit: &SpecificationDefinition, value: f64) -> Option<f32> {
    let used = match limit.bounds_in_force() {
        (None, Some(max)) if max > 0.0 => value / max,
        (Some(min), None) if min > 0.0 && value > 0.0 => min / value,
        (Some(min), Some(max)) if max > min => {
            (value - (min + max) * 0.5).abs() / ((max - min) * 0.5)
        }
        _ => return None,
    };
    Some(used.clamp(0.0, 1.0) as f32)
}

/// `message` as a sentence: a capital first letter and no closing stop, as
/// a status reads.
fn sentence(message: &str) -> String {
    let message = message.trim().trim_end_matches('.');
    // A sentence that opens on a measure's name ("phaseMargin finds …")
    // keeps the name as it is written.
    let first_word = message.split_whitespace().next().unwrap_or_default();
    if !first_word.chars().all(|ch| ch.is_lowercase()) {
        return message.to_owned();
    }
    let mut characters = message.chars();
    match characters.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), characters.as_str()),
        None => String::new(),
    }
}
