//! Corners & sweeps in Monte Carlo mode: how the trials are drawn, and the
//! statistical parameters they vary.
//!
//! The Sampling form sets what varies (process, mismatch or both), how the
//! trials spread over it, how many there are and from which seed and trial,
//! whether the nominal point runs first, whether the run stops once its
//! yield is known, and whether it keeps its trials for a later run to resume
//! from; where it does, Kept trials imports those another project kept for
//! the same campaign. The Statistical parameters table lists what the trials
//! vary: the rows the test adds, each picked from the bound model files'
//! models and parameters or from the test's variables, never typed; then the
//! model files' own statistics blocks, read from the files. Every edit is
//! one run-set transaction, so it is one step of Undo.

use egui::{Key, Ui};
use rspice_results::specification::MonteCarloSpecificationGate;
use rspice_simulation_contract::run_set::{
    MonteCarloEdit, RunSetAction, SamplingMethod, StatisticalDistribution, StatisticalParameter,
    Variation, VariesIn,
};
use rspice_ui_kit::arranged::Noted as _;
use rspice_vocabulary::quantity::StatedUnit;

use rspice_ui_kit::panels::{
    panel_body, property_row_control, property_row_control_columns, property_row_links,
    property_row_number_input, section_header,
};

use crate::ui::widgets::table::{
    Cell, CellEditor, DataTable, EditOutcome, RowKey, SortKey, TableState, TextRun,
};
use crate::ui::widgets::{
    Button, SegmentedWidth, menu_button, menu_radio_rows, segmented, segmented_fitted_width,
};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};
use crate::workbench::state::Workspace;
use crate::workbench::surfaces::verify::monte_carlo_gate;

use super::super::page_kit::{Tone, note_line};
use super::super::{page_kit, page_variables};
use super::commit_one;
use super::optimization::{fitted_columns, muted_runs};

mod tolerances;

const PARAMETERS_ID: &str = "workbench.simulate.run_set.statistics";

/// The table's heads, and which hold numbers.
const COLUMNS: [(&str, bool); 5] = [
    ("Parameter", false),
    ("Model file", false),
    ("Distribution", false),
    ("Sigma", true),
    ("Varies in", false),
];
const PARAMETER: usize = 0;
const DISTRIBUTION: usize = 2;
const SIGMA: usize = 3;
const VARIES_IN: usize = 4;

/// What the page keeps between frames: the table's selection and scroll, a
/// field or cell open for entry, the picker that is up, and what the model
/// files' statistics blocks state.
#[derive(Debug, Clone, Default)]
pub(crate) struct MonteCarloPage {
    table: TableState,
    tolerances: tolerances::Parts,
    /// The Sampling fields being typed in or refused.
    typing: Vec<TypedField>,
    /// A row's Sigma open for entry.
    sigma: Option<OpenSigma>,
    picker: Option<Picker>,
    files: Option<FileStatistics>,
}

/// What a Sampling field holds while it is typed in, and why it was refused.
/// Each field keeps its own, so the one clicked next takes nothing from the
/// one that is about to commit.
#[derive(Debug, Clone)]
struct TypedField {
    field: Field,
    text: String,
    refused: Option<String>,
}

/// Why the page's first refused text was refused, while its field still
/// holds it.
pub(super) fn refused_field(page: &MonteCarloPage) -> Option<String> {
    page.typing
        .iter()
        .find_map(|typed| typed.refused.clone())
        .or_else(|| page.sigma.as_ref().and_then(OpenSigma::refusal))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Trials,
    Seed,
    FirstTrial,
    Confidence,
}

#[derive(Debug, Clone)]
struct OpenSigma {
    row: String,
    text: String,
    focus: bool,
    /// The text the run set last refused here, and why: said at the field
    /// while the field still holds it.
    refused: Option<(String, String)>,
}

impl OpenSigma {
    /// Why the field's text was refused, while it still holds that text.
    fn refusal(&self) -> Option<String> {
        self.refused
            .as_ref()
            .filter(|(text, _)| *text == self.text)
            .map(|(_, reason)| reason.clone())
    }
}

/// A picker up over a row's cell; `row` is `None` for the row Add
/// parameter is adding.
#[derive(Debug, Clone)]
struct Picker {
    row: Option<String>,
    kind: PickerKind,
    at: egui::Pos2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerKind {
    Parameter,
    Distribution,
    VariesIn,
    Row,
}

/// What the bound model files' statistics blocks state, and the files and
/// bytes it was read from.
#[derive(Debug, Clone)]
struct FileStatistics {
    read_from: Vec<(String, rspice_vocabulary::product::ContentDigest)>,
    rows: Vec<(String, rspice_simulation::monte_carlo::FileStatistic)>,
}

/// One model file a parameter can be picked from: its name, its models
/// (a binned model once, by its base name) each with its parameters.
struct PickFile {
    library: String,
    file: String,
    models: Vec<(String, Vec<String>)>,
}

/// What a pick names.
struct Picked {
    parameter: String,
    model: Option<String>,
    file: String,
}

/// The file a library is shown by: its root file's name, else its own.
fn file_name(root: Option<&std::path::Path>, library: &str) -> String {
    root.and_then(std::path::Path::file_name).map_or_else(
        || library.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// A model's base name: `nch` for `nch.3`, a bin of it.
fn base_name(model: &str) -> &str {
    match model.rsplit_once('.') {
        Some((base, bin)) if !base.is_empty() && bin.chars().all(|ch| ch.is_ascii_digit()) => base,
        _ => model,
    }
}

/// The model files the test reads, each with its models and their
/// parameters.
fn pickable(model: &Model) -> Vec<PickFile> {
    model
        .files_read()
        .into_iter()
        .map(|library| {
            let mut models: Vec<(String, Vec<String>)> = Vec::new();
            for definition in library.models.values() {
                let base = base_name(&definition.name).to_owned();
                let at = match models.iter().position(|(name, _)| *name == base) {
                    Some(at) => at,
                    None => {
                        models.push((base, Vec::new()));
                        models.len() - 1
                    }
                };
                let parameters = &mut models[at].1;
                for name in definition.parameters.keys() {
                    let name = name.to_ascii_lowercase();
                    if !parameters.contains(&name) {
                        parameters.push(name);
                    }
                }
            }
            models.sort_by(|left, right| left.0.cmp(&right.0));
            for (_, parameters) in &mut models {
                parameters.sort();
            }
            PickFile {
                library: library.name.clone(),
                file: file_name(library.root_path.as_deref(), &library.name),
                models,
            }
        })
        .collect()
}

/// Whether a row names something the test can still read: a model a file it
/// reads defines, or one of the test's variables.
fn names_something(model: &Model, row: &StatisticalParameter) -> bool {
    match &row.model {
        Some(card) => model.files_read().into_iter().any(|library| {
            library
                .models
                .keys()
                .any(|name| base_name(name).eq_ignore_ascii_case(card))
        }),
        None => model.test_variables().named(&row.parameter).is_some(),
    }
}

/// What the statistics blocks of the model files the test reads state, read
/// again only when the files read or their bytes change.
fn file_statistics<'p>(model: &Model, page: &'p mut MonteCarloPage) -> &'p FileStatistics {
    let read_from: Vec<(String, rspice_vocabulary::product::ContentDigest)> = model
        .files_read()
        .into_iter()
        .map(|library| {
            (
                library.name.clone(),
                crate::state::model_library::model_library_source_digest(library),
            )
        })
        .collect();
    if page
        .files
        .as_ref()
        .is_none_or(|files| files.read_from != read_from)
    {
        let mut rows = Vec::new();
        for library in model.files_read() {
            for source in &library.source_contents {
                let file = file_name(Some(&source.path), &library.name);
                if let Ok(stated) =
                    rspice_simulation::monte_carlo::file_statistics(&source.path, source.text())
                {
                    rows.extend(stated.into_iter().map(|row| (file.clone(), row)));
                }
            }
        }
        page.files = Some(FileStatistics { read_from, rows });
    }
    page.files.as_ref().expect("read above")
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let digits = page_variables::significant_digits(cx.model);
    panel_body(ui, |ui| {
        section_header(ui, "Sampling", None);
        sampling(ui, cx);
        tolerances::show(ui, cx);
        section_header(ui, "Statistical parameters", None);
        parameters(ui, cx, digits);
    });
    pickers(ui, cx);
    tolerances::overlays(ui, cx);
}

/// The Sampling form.
fn sampling(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let setup = cx.model.sim_setup.run_set.monte_carlo.clone();
    let variations = Variation::ALL.map(Variation::label);
    let methods = SamplingMethod::ALL.map(SamplingMethod::label);
    // The two groups stand one above the other at one width, the wider
    // group's fitted width, so neither reads ragged against the other.
    let width = segmented_fitted_width(ui, &variations).max(segmented_fitted_width(ui, &methods));
    let mut chosen = Variation::ALL
        .iter()
        .position(|held| *held == setup.variation)
        .unwrap_or(0);
    if property_row_control(ui, "Variation", |ui| {
        ui.set_max_width(width);
        segmented(
            ui,
            "simulate.monte_carlo.variation",
            &variations,
            &mut chosen,
            SegmentedWidth::Equal,
        )
    }) {
        edit(cx, MonteCarloEdit::SetVariation(Variation::ALL[chosen]));
    }
    let mut chosen = SamplingMethod::ALL
        .iter()
        .position(|held| *held == setup.method)
        .unwrap_or(0);
    if property_row_control(ui, "Method", |ui| {
        ui.set_max_width(width);
        segmented(
            ui,
            "simulate.monte_carlo.method",
            &methods,
            &mut chosen,
            SegmentedWidth::Equal,
        )
    }) {
        edit(cx, MonteCarloEdit::SetMethod(SamplingMethod::ALL[chosen]));
    }
    number_field(
        ui,
        cx,
        Field::Trials,
        setup.trials.to_string(),
        "How many trials the run draws.",
    );
    number_field(
        ui,
        cx,
        Field::Seed,
        setup.seed.to_string(),
        "The seed every trial is drawn from: the same seed draws the same trials.",
    );
    number_field(
        ui,
        cx,
        Field::FirstTrial,
        setup.first_trial.to_string(),
        "The trial the run starts at, to run again from one trial on.",
    );
    if let Some(on) = switch_row(ui, "Run nominal first", setup.nominal_first, None) {
        edit(cx, MonteCarloEdit::SetNominalFirst(on));
    }
    stop_when_known(ui, cx, setup.stop_when_known);
    number_field(
        ui,
        cx,
        Field::Confidence,
        format!("{} %", setup.confidence_pct),
        "How sure the run is of each yield before it stops.",
    );
    if let Some(on) = switch_row(
        ui,
        "Save each trial's parameters",
        setup.save_parameters,
        None,
    ) {
        edit(cx, MonteCarloEdit::SetSaveParameters(on));
    }
    if let Some(on) = switch_row(ui, "Retain trials for resume", setup.retain_trials, None) {
        edit(cx, MonteCarloEdit::SetRetainTrials(on));
    }
    if setup.retain_trials && setup.method != SamplingMethod::Random {
        let sentence = format!(
            "{} sampling spreads the trials over their number, so a run of another number of \
             trials draws and solves every trial again.",
            setup.method.label()
        );
        // Under the switch it is about, in the value column.
        let row = ui.available_rect_before_wrap();
        let (_, column) = property_row_control_columns(ui, row.width());
        let under = row.with_min_x(row.left() + column);
        ui.scope_builder(egui::UiBuilder::new().max_rect(under), |ui| {
            note_line(ui, &sentence, Tone::Dim)
        });
        ui.add_space(crate::ui::tokens::FORM_ROW_GAP);
    }
    if setup.retain_trials
        && property_row_control(ui, "Kept trials", |ui| {
            Button::new("Import\u{2026}")
                .show(ui)
                .on_hover_text(
                    "Read the trials another project kept for this campaign; the next run \
                     adopts them rather than solving them again.",
                )
                .clicked()
        })
    {
        super::kept_trials::import_from_file(ui.ctx(), cx);
    }
}

/// Whether the run stops once its yield is known, and the yield it is known
/// against, which leads to where Verify sets it. A run with no yield target
/// has nothing to stop at, so the switch waits for one: off, and grey, while
/// it keeps what it was set to.
fn stop_when_known(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, held: bool) {
    let target = match monte_carlo_gate(cx.model) {
        MonteCarloSpecificationGate::NotGated => None,
        MonteCarloSpecificationGate::YieldAtLeast { percent } => Some(format!("{percent} %")),
    };
    let set = ui
        .add_enabled_ui(target.is_some(), |ui| {
            switch_row(
                ui,
                "Stop when yield is known",
                held && target.is_some(),
                target
                    .is_none()
                    .then_some("The run needs a yield target to stop at."),
            )
        })
        .inner;
    if let Some(on) = set {
        edit(cx, MonteCarloEdit::SetStopWhenKnown(on));
    }
    let row = [(
        target.unwrap_or_else(|| "Not set".to_owned()),
        "The Monte Carlo gate sets it, among the test's acceptance settings in Verify.".to_owned(),
    )];
    if property_row_links(ui, "Yield target", &row).is_some() {
        cx.state.verification_page = crate::state::VerificationPage::Specifications;
        // The acceptance settings are what the inspector shows with no
        // specification selected.
        cx.state.selected_specification = None;
        cx.wb.activate(Workspace::Verify);
    }
}

impl Field {
    const fn label(self) -> &'static str {
        match self {
            Self::Trials => "Trials",
            Self::Seed => "Seed",
            Self::FirstTrial => "First trial",
            Self::Confidence => "Confidence",
        }
    }

    /// The edit `text` asks for, or why it is not one.
    fn read(self, text: &str) -> Result<MonteCarloEdit, String> {
        let text = text.trim();
        match self {
            Self::Trials => text
                .parse::<u32>()
                .ok()
                .filter(|trials| *trials > 0)
                .map(MonteCarloEdit::SetTrials)
                .ok_or_else(|| "Trials must be a whole number of 1 or more.".to_owned()),
            Self::Seed => text
                .parse::<u64>()
                .map(MonteCarloEdit::SetSeed)
                .map_err(|_| "The seed must be a whole number of 0 or more.".to_owned()),
            Self::FirstTrial => text
                .parse::<u32>()
                .ok()
                .filter(|first| *first > 0)
                .map(MonteCarloEdit::SetFirstTrial)
                .ok_or_else(|| "The first trial must be a whole number of 1 or more.".to_owned()),
            Self::Confidence => text
                .trim_end_matches('%')
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|confidence| *confidence > 0.0 && *confidence < 100.0)
                .map(MonteCarloEdit::SetConfidence)
                .ok_or_else(|| "Confidence must be above 0 % and below 100 %.".to_owned()),
        }
    }
}

/// One of the form's typed fields: what it holds, kept as typed while it has
/// the keyboard, committed when it lets go.
fn number_field(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    field: Field,
    held: String,
    hint: &str,
) {
    let typing = &mut cx.state.run_set.monte_carlo.typing;
    let typed = typing
        .iter()
        .position(|typed| typed.field == field)
        .map(|at| typing.remove(at));
    let was_typed = typed.is_some();
    let (mut text, refused) =
        typed.map_or_else(|| (held.clone(), None), |typed| (typed.text, typed.refused));
    let response = property_row_number_input(ui, field.label(), &mut text, refused.is_some());
    let response = match &refused {
        Some(reason) => response.on_hover_text(reason.as_str()),
        None => response.on_hover_text(hint),
    };
    let escaped = ui.input(|input| input.key_pressed(Key::Escape));
    // A field that lost the keyboard while the page was not drawn commits
    // the first time it is drawn again.
    let released = response.lost_focus()
        || (was_typed && refused.is_none() && !response.has_focus())
        || (response.has_focus() && ui.input(|input| input.key_pressed(Key::Enter)));
    let kept = if released && !escaped {
        if text.trim() == held.trim() {
            return;
        }
        match field.read(&text) {
            Ok(change) => {
                edit(cx, change);
                return;
            }
            Err(reason) => {
                record_plan_refusal(cx, reason.clone());
                Some(reason)
            }
        }
    } else if !escaped && (response.has_focus() || refused.is_some()) {
        refused
    } else {
        return;
    };
    cx.state.run_set.monte_carlo.typing.push(TypedField {
        field,
        text,
        refused: kept,
    });
}

/// A switch on the form, centred on its label's line; the value it was
/// turned to.
fn switch_row(ui: &mut Ui, label: &str, held: bool, grey: Option<&str>) -> Option<bool> {
    let mut on = held;
    let changed = property_row_control(ui, label, |ui| {
        let field = ui.max_rect();
        let tall = crate::ui::tokens::Tokens::get(ui.ctx()).metrics.ctl_h;
        let rect = egui::Rect::from_center_size(
            field.center(),
            egui::vec2(field.width(), tall.max(field.height())),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                let switch = page_kit::switch_cell(ui, label, &mut on);
                match grey {
                    Some(why) => switch.on_disabled_hover_text(why),
                    None => switch,
                }
                .changed()
            },
        )
        .inner
    });
    changed.then_some(on)
}

/// A sigma as its cell shows it: the number bright, its unit muted. A
/// percentage reads as one; an absolute sigma in its parameter's unit
/// (`4.2 mV`), or, where no unit is known, with the SPICE prefix of its
/// decade alone (`4.2m`).
fn sigma_text(row: &StatisticalParameter, unit: Option<&str>, digits: usize) -> String {
    use rspice_results::number_format::{fmt_si_significant, prefixed_number};
    if row.percent {
        fmt_si_significant(row.sigma, "%", digits)
    } else if let Some(unit) = unit {
        fmt_si_significant(row.sigma, unit, digits)
    } else {
        prefixed_number(row.sigma, digits)
    }
}

/// The unit of a row's parameter: what the model parameter table states for
/// its card's device type and level, the card read from the file the test
/// reads that defines it. A variable's row, a card no such file defines, and
/// a parameter the table does not list have none.
fn parameter_unit(model: &Model, row: &StatisticalParameter) -> Option<&'static str> {
    let card = row.model.as_deref()?;
    model.files_read().into_iter().find_map(|library| {
        let (_, device) = library
            .models
            .iter()
            .find(|(name, _)| base_name(name).eq_ignore_ascii_case(card))?;
        rspice_simulation::monte_carlo::model_parameter_unit(
            device.spice_type.as_deref()?,
            device.spice_level,
            &row.parameter,
        )
    })
}

/// Every row's sigma as its cell shows it, each to the decimals of the most
/// precise, so the column's decimal points line up: `2.0 %` under `2.5 %`.
fn sigma_column(model: &Model, rows: &[StatisticalParameter], digits: usize) -> Vec<String> {
    let texts = rows
        .iter()
        .map(|row| sigma_text(row, parameter_unit(model, row), digits))
        .collect::<Vec<_>>();
    let decimals = texts.iter().map(|text| decimals_of(text)).max();
    texts
        .into_iter()
        .map(|text| padded(&text, decimals.unwrap_or(0)))
        .collect()
}

/// Where a reading's number ends: after its sign, digits and decimal point.
fn number_end(text: &str) -> usize {
    let unsigned = text.trim_start_matches(['-', '\u{2212}']);
    let sign = text.len() - unsigned.len();
    sign + unsigned
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(unsigned.len())
}

/// The digits after a reading's decimal point.
fn decimals_of(text: &str) -> usize {
    text[..number_end(text)]
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len())
}

/// A trimmed reading given back the zeros its trimming dropped, to
/// `decimals` places; its rounding is unchanged.
fn padded(text: &str, decimals: usize) -> String {
    let (number, rest) = text.split_at(number_end(text));
    let have = decimals_of(number);
    if have >= decimals {
        return text.to_owned();
    }
    let mut out = number.to_owned();
    if have == 0 {
        out.push('.');
    }
    out.extend(std::iter::repeat_n('0', decimals - have));
    out.push_str(rest);
    out
}

/// A sigma as its cell opens for entry: every digit, in its unit.
fn sigma_written(row: &StatisticalParameter, cx: &Cx<'_, SimulateFeature>) -> String {
    let unit = if row.percent {
        "%"
    } else {
        parameter_unit(cx.model, row).unwrap_or_default()
    };
    rspice_results::verification::written_bound(
        row.sigma,
        StatedUnit::difference_in(unit),
        cx.model.preferences.quantity_presentation_policy(),
        cx.wb.number_locale,
    )
}

/// The statistical parameters: the test's rows, then the model files'
/// statistics blocks.
fn parameters(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, digits: usize) {
    let setup = cx.model.sim_setup.run_set.monte_carlo.clone();
    let model = &*cx.model;
    let files = file_statistics(model, &mut cx.state.run_set.monte_carlo)
        .rows
        .clone();
    let adding = cx
        .state
        .run_set
        .monte_carlo
        .picker
        .as_ref()
        .is_some_and(|picker| picker.row.is_none());
    let sigmas = sigma_column(model, &setup.parameters, digits);
    let mut cells: Vec<Vec<Cell>> = setup
        .parameters
        .iter()
        .zip(&sigmas)
        .map(|(row, sigma)| {
            let parameter = if names_something(model, row) {
                Cell::code(row.label())
            } else {
                Cell::problem(
                    format!("{}: no bound model file or variable names it", row.label()),
                    crate::ui::widgets::Problem::Failure,
                )
            };
            let file = if row.model.is_none() && row.file.is_empty() {
                Cell::faint("Variable")
            } else {
                Cell::text(row.file.clone())
            };
            vec![
                parameter.editable(),
                file,
                Cell::text(row.distribution.label()).editable(),
                Cell::runs(muted_runs(sigma))
                    .sort_by(SortKey::Number(row.sigma))
                    .editable(),
                Cell::text(row.varies_in.label()).editable(),
            ]
        })
        .collect();
    if adding {
        cells.push(vec![
            Cell::faint("Pick a parameter"),
            Cell::empty(),
            Cell::faint(StatisticalDistribution::Gaussian.label()),
            Cell::faint("1 %"),
            Cell::faint(VariesIn::Process.label()),
        ]);
    }
    let own = cells.len();
    for (file, row) in &files {
        let spread = if row.percent {
            format!("{} %", row.spread)
        } else {
            row.spread.clone()
        };
        cells.push(vec![
            Cell::code(row.parameter.clone()),
            Cell::runs(vec![
                TextRun::Value(file.clone()),
                TextRun::Muted(" \u{00b7} statistics block".to_owned()),
            ]),
            Cell::text(row.distribution),
            Cell::runs(muted_runs(&spread)),
            Cell::text(row.varies_in.label()),
        ]);
    }
    if cells.is_empty() {
        let _ = page_kit::card_empty(
            ui,
            "No model or variable variations. Choose Add parameter to include one.",
        );
        return;
    }
    let heads = COLUMNS.map(|(head, _)| head);
    let numeric = COLUMNS.map(|(_, numeric)| numeric);
    let columns = fitted_columns(ui, &heads, &numeric, &cells);
    let keys: Vec<RowKey> = setup
        .parameters
        .iter()
        .map(|row| RowKey::from(row.id.as_str()))
        .chain(adding.then(|| RowKey::from("adding")))
        .chain(
            files
                .iter()
                .map(|(file, row)| RowKey::from(format!("{file}/{}", row.parameter).as_str())),
        )
        .collect();

    let page = &mut cx.state.run_set.monte_carlo;
    let mut open = page
        .sigma
        .take()
        .filter(|open| setup.parameters.iter().any(|row| row.id == open.row));
    let refusal = open.as_ref().and_then(OpenSigma::refusal);
    let editor = open.as_mut().and_then(|open| {
        let row = setup.parameters.iter().position(|row| row.id == open.row)?;
        Some(CellEditor {
            row,
            column: SIGMA,
            text: &mut open.text,
            focus: std::mem::take(&mut open.focus),
        })
    });
    let height = ui.available_height();
    let response = DataTable::new(PARAMETERS_ID, &columns, cells.len())
        .state(&mut page.table)
        .keys(&keys)
        .cell_selection()
        .standard_rows()
        .max_height(height)
        .editing(editor)
        .editor_refusal(refusal.as_deref())
        .show(ui, |index| cells[index].clone());

    match response.edited {
        Some(EditOutcome::Cancel) => open = None,
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some(typed) = open.take()
                && let Err(reason) = commit_sigma(cx, &typed)
            {
                open = Some(OpenSigma {
                    focus: true,
                    refused: Some((typed.text.clone(), reason)),
                    ..typed
                });
            }
        }
        None => {}
    }
    if let Some((index, column)) = response.edit
        && let Some(row) = setup.parameters.get(index)
    {
        let at = ui
            .ctx()
            .input(|input| input.pointer.interact_pos())
            .unwrap_or_else(|| ui.min_rect().left_top());
        let picker = |kind| {
            Some(Picker {
                row: Some(row.id.clone()),
                kind,
                at,
            })
        };
        let page = &mut cx.state.run_set.monte_carlo;
        match column {
            PARAMETER => page.picker = picker(PickerKind::Parameter),
            DISTRIBUTION => page.picker = picker(PickerKind::Distribution),
            VARIES_IN => page.picker = picker(PickerKind::VariesIn),
            SIGMA => {
                open = Some(OpenSigma {
                    row: row.id.clone(),
                    text: sigma_written(row, cx),
                    focus: true,
                    refused: None,
                });
            }
            _ => {}
        }
    }
    if let Some(request) = response.context_menu
        && request.cell.row < own
        && let Some(row) = setup.parameters.get(request.cell.row)
    {
        cx.state.run_set.monte_carlo.picker = Some(Picker {
            row: Some(row.id.clone()),
            kind: PickerKind::Row,
            at: request.position,
        });
    }
    let delete = response.delete && open.is_none();
    cx.state.run_set.monte_carlo.sigma = open;
    if delete
        && let Some(index) = cx.state.run_set.monte_carlo.table.selected_row()
        && let Some(row) = setup.parameters.get(index)
    {
        edit(cx, MonteCarloEdit::RemoveParameter { id: row.id.clone() });
    }
}

/// Commit what was typed into a row's Sigma, or say why not: a number, or a
/// percentage of the parameter's value.
fn commit_sigma(cx: &mut Cx<'_, SimulateFeature>, typed: &OpenSigma) -> Result<(), String> {
    let text = typed.text.trim();
    let (stem, percent) = match text.strip_suffix('%') {
        Some(stem) => (stem.trim(), true),
        None => (text, false),
    };
    let unit = cx
        .model
        .sim_setup
        .run_set
        .monte_carlo
        .parameter(&typed.row)
        .filter(|_| !percent)
        .and_then(|row| parameter_unit(cx.model, row))
        .unwrap_or_default();
    let policy = cx.model.preferences.quantity_presentation_policy();
    let sigma = StatedUnit::difference_in(unit)
        .read_understood(stem, policy, cx.wb.number_locale)
        .map_err(|error| error.to_string())
        .and_then(|sigma| {
            if sigma >= 0.0 {
                Ok(sigma)
            } else {
                Err(format!("{text}: a sigma is zero or more."))
            }
        });
    let sigma = match sigma {
        Ok(sigma) => sigma,
        Err(reason) => {
            record_plan_refusal(cx, reason.clone());
            return Err(reason);
        }
    };
    commit_one(
        cx,
        RunSetAction::MonteCarlo(MonteCarloEdit::SetSigma {
            id: typed.row.clone(),
            sigma,
            percent,
        }),
    )
}

/// The parameter, distribution and varies-in pickers, and the row menu.
fn pickers(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(picker) = cx.state.run_set.monte_carlo.picker.clone() else {
        return;
    };
    let setup = &cx.model.sim_setup.run_set.monte_carlo;
    let row = picker
        .row
        .as_ref()
        .and_then(|id| setup.parameter(id))
        .cloned();
    if picker.row.is_some() && row.is_none() {
        cx.state.run_set.monte_carlo.picker = None;
        return;
    }
    let files = if picker.kind == PickerKind::Parameter {
        pickable(cx.model)
    } else {
        Default::default()
    };
    let variables: Vec<String> = (picker.kind == PickerKind::Parameter)
        .then(|| {
            page_variables::plan_id(cx.model).map(|_| {
                cx.model
                    .test_variables()
                    .iter()
                    .map(|variable| variable.name.clone())
                    .collect()
            })
        })
        .flatten()
        .unwrap_or_default();
    let menu_id = egui::Id::new((PARAMETERS_ID, "picker"));
    let mut open = true;
    let mut chosen: Option<MonteCarloEdit> = None;
    let mut picked: Option<Picked> = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(picker.at),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| match picker.kind {
        PickerKind::Parameter => {
            if files.is_empty() && variables.is_empty() {
                ui.label("Bind a model file on the Models page, or add a variable.");
            }
            for file in &files {
                menu_button(ui, &file.file, |ui| {
                    for (model, parameters) in &file.models {
                        menu_button(ui, model, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(ui.ctx().content_rect().height() * 0.5)
                                .show(ui, |ui| {
                                    for parameter in parameters {
                                        if ui.button(parameter).clicked() {
                                            picked = Some(Picked {
                                                parameter: parameter.clone(),
                                                model: Some(model.clone()),
                                                file: file.file.clone(),
                                            });
                                        }
                                    }
                                })
                                .noted(ui.ctx());
                        });
                    }
                })
                .response
                .on_hover_text(format!("Library {}", file.library));
            }
            if !variables.is_empty() {
                menu_button(ui, "Variables", |ui| {
                    for name in &variables {
                        if ui.button(name).clicked() {
                            picked = Some(Picked {
                                parameter: name.clone(),
                                model: None,
                                file: String::new(),
                            });
                        }
                    }
                });
            }
            if picked.is_some() {
                ui.close();
            }
        }
        PickerKind::Distribution => {
            let Some(row) = &row else { return };
            let names = StatisticalDistribution::ALL.map(StatisticalDistribution::label);
            let held = StatisticalDistribution::ALL
                .iter()
                .position(|held| *held == row.distribution)
                .unwrap_or(usize::MAX);
            if let Some(index) = menu_radio_rows(ui, &names, held, false) {
                chosen = Some(MonteCarloEdit::SetDistribution {
                    id: row.id.clone(),
                    distribution: StatisticalDistribution::ALL[index],
                })
                .filter(|_| index != held);
                ui.close();
            }
        }
        PickerKind::VariesIn => {
            let Some(row) = &row else { return };
            let names = VariesIn::ALL.map(VariesIn::label);
            let held = VariesIn::ALL
                .iter()
                .position(|held| *held == row.varies_in)
                .unwrap_or(usize::MAX);
            if let Some(index) = menu_radio_rows(ui, &names, held, false) {
                chosen = Some(MonteCarloEdit::SetVariesIn {
                    id: row.id.clone(),
                    varies_in: VariesIn::ALL[index],
                })
                .filter(|_| index != held);
                ui.close();
            }
        }
        PickerKind::Row => {
            let Some(row) = &row else { return };
            if ui
                .add(egui::Button::new("Delete").shortcut_text("Del"))
                .clicked()
            {
                chosen = Some(MonteCarloEdit::RemoveParameter { id: row.id.clone() });
                ui.close();
            }
        }
    });
    if !open || chosen.is_some() || picked.is_some() {
        cx.state.run_set.monte_carlo.picker = None;
    }
    if let Some(Picked {
        parameter,
        model,
        file,
    }) = picked
    {
        chosen = Some(match &row {
            Some(row) => MonteCarloEdit::SetParameter {
                id: row.id.clone(),
                parameter,
                model,
                file,
            },
            None => MonteCarloEdit::AddParameter {
                parameter,
                model,
                file,
            },
        });
    }
    if let Some(change) = chosen {
        let adding = matches!(change, MonteCarloEdit::AddParameter { .. });
        let landed = commit_one(cx, RunSetAction::MonteCarlo(change));
        let rows = &cx.model.sim_setup.run_set.monte_carlo.parameters;
        if adding
            && landed.is_ok()
            && let Some(row) = rows.last()
        {
            let (index, id) = (rows.len() - 1, row.id.clone());
            cx.state
                .run_set
                .monte_carlo
                .table
                .select(index, Some(RowKey::from(id.as_str())));
        }
    }
}

/// Add parameter: a row for the parameter picked next, with its picker up
/// at `at`.
pub(super) fn add_parameter(cx: &mut Cx<'_, SimulateFeature>, at: egui::Pos2) {
    cx.state.run_set.monte_carlo.picker = Some(Picker {
        row: None,
        kind: PickerKind::Parameter,
        at,
    });
}

/// Apply one change to the Monte Carlo setup, as one step of Undo.
fn edit(cx: &mut Cx<'_, SimulateFeature>, change: MonteCarloEdit) {
    let _ = commit_one(cx, RunSetAction::MonteCarlo(change));
}

#[cfg(test)]
mod tests;
