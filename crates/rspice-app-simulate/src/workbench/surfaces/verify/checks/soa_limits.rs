//! The plan's safe-operating-area limits, set up where their checks are read.
//!
//! One band of what governs every rule (whether transients are checked at
//! all, the warning and critical thresholds, whether model ratings are read)
//! over one table of the rules: the four default limits, then each scoped
//! rule. A scoped rule's further terms, its duration policy, derating and
//! curves, are edited under the table while it is selected. What a sign
//! convention or a scope spelling means is the hover of the column or field
//! it belongs to; the page says nothing a label or a column cannot.
//!
//! An edit commits as one plan change, by the same rule as an analysis form:
//! a typed field commits when it lets go, a tick at once, and text that does
//! not read stays where it was typed with the reason.

use egui::{Align, Layout, Rect, Response, Sense, Ui, UiBuilder, pos2, vec2};
use rspice_simulation_contract::design_variable_quantity::typed_quantity;
use rspice_simulation_contract::soa_draft::SoaConfig;
use rspice_ui_kit::arranged::Noted as _;

use crate::quantity::{QuantityPresentationPolicy, StatedUnit, UiNumberLocale};
use crate::simulation::dialog::SoaDialogState;
use crate::simulation::dialog::soa::{SoaEnvelopeDraft, SoaRuleDraft};
use crate::state::VerificationPage;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, FORM_ROW_GAP, Tokens};
use crate::ui::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, LineHeights, RowKey, TABLE_EDGE_INSET,
    TableState, TextRun,
};
use crate::ui::widgets::{
    Button, CHECK_BOX_SIDE, CheckState, mono_input_with_unit, paint_check_box, select,
};
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight};
use crate::workbench::state::SoaLimitsDraft;
use crate::workbench::surfaces::simulate::drafts;

use super::super::toolbar::TOOLBAR_H;

/// What the page bar asks of the limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BarRequest {
    AddRule,
    RemoveRule,
}

/// The rules table's id, and the key its state is kept under.
const RULES_TABLE: &str = "verify.checks.soa_rules";

/// The default limits, in the order the table lists them, each with its
/// terminal order.
const DEFAULTS: [(&str, &str); 4] = [
    ("Vgs", "V(g) \u{2212} V(s)"),
    ("Vds", "V(d) \u{2212} V(s)"),
    ("Vbe", "V(b) \u{2212} V(e)"),
    ("Vce", "V(c) \u{2212} V(e)"),
];

/// The table's columns, in the page's order.
const ON: usize = 0;
const LIMIT: usize = 2;
const DEVICES: usize = 3;
const MODELS: usize = 4;

/// The On column's width: its head's inset, box, gap and word, and the
/// inset before the next column.
const ON_WIDTH: f32 = 56.0;
/// Between a check box and its words; the band's groups are a bar's.
const CHECK_GAP: f32 = 6.0;
const BAND_GROUP_GAP: f32 = 16.0;
/// A threshold's field, as wide as "120 %" with room to edit it.
const THRESHOLD_W: f32 = 72.0;
/// The words column of a selected rule's terms.
const TERM_LABEL_W: f32 = 200.0;

const HOVER_CHECK_EACH: &str = "Every transient in the test is checked over its own window, and each check is a row of this view.";
const HOVER_WARNING: &str = "Blank turns the warning band off. 0 to 100 % of the limit.";
const HOVER_CRITICAL: &str = "Blank turns the critical band off. 100 % of the limit or more.";
const HOVER_RATINGS: &str = "Read the voltage ratings the selected models state. They replace \
    matching default limits; scoped rules override them.";
const HOVER_ON: &str = "A rule is checked while ticked. An unticked rule is kept as written and \
    not evaluated.";
const HOVER_RULE: &str = "Voltages follow the named terminal order: Vgs = V(g) \u{2212} V(s), \
    Vak = V(anode) \u{2212} V(cathode). Currents are positive into the named terminal. A scoped \
    rule overrides a matching default within its scope.";
const HOVER_LIMIT: &str = "The largest magnitude allowed. Temperature is entered in \u{b0}C and \
    reported in kelvin; power is the model's conductive power.";
const HOVER_DEVICES: &str = "Exact names separated by spaces, or empty for every device; a \
    subcircuit device is X1.M1. The default limits read the plan-wide scope, which bounds every \
    rule.";
const HOVER_MODELS: &str = "Exact model names separated by spaces, or empty for every model; a \
    subcircuit's own model is CELL::NM.";

/// The one cell open for entry.
#[derive(Debug, Clone)]
struct OpenCell {
    row: usize,
    column: usize,
    text: String,
    seed: String,
    focus: bool,
}

/// The scoped rule selected in the table, by its place in the plan's rules.
pub(super) fn selected_rule(ctx: &egui::Context) -> Option<usize> {
    ctx.data(|data| data.get_temp::<TableState>(egui::Id::new(RULES_TABLE)))
        .and_then(|state| state.selected_row())
        .and_then(|row| row.checked_sub(DEFAULTS.len()))
}

/// Draw the limits and commit what they hold once a field lets go.
pub(super) fn editor(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, request: Option<BarRequest>) {
    let committed = cx.model.sim_setup.soa_checks.clone();
    let held = cx.state.verification.checks_soa_draft.take();
    let mut working = held
        .as_ref()
        .map_or_else(|| committed.clone(), |draft| draft.limits.clone());
    if let Some(refusal) = held.as_ref().and_then(|draft| draft.refusal.as_deref()) {
        let _ = crate::ui::widgets::problem_line(ui, crate::ui::widgets::Problem::Failure, refusal);
    }
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let policy = cx.model.preferences.quantity_presentation_policy();
    let locale = cx.wb.number_locale;
    drafts::note_spelling(ui, policy, locale);
    band(ui, &mut working);
    rules(ui, &mut working, request, (policy, locale));

    // What is typed stays here until its field lets go, to another field of
    // the limits too: each is committed as it is left.
    let typing = ui
        .ctx()
        .text_edit_focused()
        .then(|| ui.memory(|memory| memory.focused()))
        .flatten();
    let still_typing =
        typing.is_some() && held.as_ref().is_some_and(|draft| draft.typing == typing);
    let refusal = held
        .filter(|draft| draft.limits == working)
        .and_then(|draft| draft.refusal);
    // Refused once, and not changed since: not refused again every frame.
    let refusal = if still_typing || refusal.is_some() || working == committed {
        refusal
    } else {
        commit(cx, working.clone()).err()
    };
    if refusal.is_some() || typing.is_some() {
        cx.state.verification.checks_soa_draft = Some(SoaLimitsDraft {
            limits: working,
            refusal,
            typing,
        });
    }
}

/// Make `limits` the plan's SOA limits, as one plan change: one revision,
/// one receipt, one step of the setup's history. Limits that do not read are
/// refused and change nothing, unless they are switched off.
pub(crate) fn commit(
    cx: &mut Cx<'_, SimulateFeature>,
    limits: Option<SoaDialogState>,
) -> Result<(), String> {
    let in_force = limits.as_ref().filter(|limits| limits.is_on());
    if let Some(problem) = in_force.and_then(SoaDialogState::limits_problem) {
        return Err(problem);
    }
    let mut candidate = cx.model.sim_setup.clone();
    let detail = if in_force.is_some() {
        "Updated the SOA limits every transient is checked against."
    } else {
        "Stopped checking transients against SOA limits."
    };
    candidate.soa_checks = limits;
    let receipt = candidate
        .commit_active_plan_configuration_change(detail)
        .map_err(|error| error.to_string())?;
    let before = cx.model.setup_snapshot(SetupParts::SOA_CHECKS);
    cx.model.sim_setup = candidate;
    cx.model
        .record_setup_change(VerificationPage::Checks.label(), before);
    invalidate_preflight(cx);
    cx.model.record_plan_receipt(receipt.status_line());
    Ok(())
}

/// The limits a plan starts checking with.
fn starting_limits() -> SoaDialogState {
    let mut limits = SoaDialogState::from_config(&SoaConfig::default());
    limits.ensure_initialized();
    limits
}

/// Whether `limits` check each transient.
pub(super) fn checks_transients(limits: Option<&SoaDialogState>) -> bool {
    limits.is_some_and(SoaDialogState::is_on)
}

/// Check each transient, or none. The limits entered stay as they are.
pub(super) fn switch(limits: &mut Option<SoaDialogState>, on: bool) {
    match limits {
        Some(limits) => limits.switched_off = !on,
        None if on => *limits = Some(starting_limits()),
        None => {}
    }
}

/// The band over the table: whether transients are checked, the two
/// thresholds and model ratings, one control tall, ruled under, and on the
/// table's inset. While transients are not checked the rest stands greyed at
/// what was entered, or at what a plan starts with.
fn band(ui: &mut Ui, limits: &mut Option<SoaDialogState>) {
    let t = Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), TOOLBAR_H), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    let inner = Rect::from_min_max(
        pos2(rect.left() + TABLE_EDGE_INSET, rect.top()),
        pos2(rect.right() - TABLE_EDGE_INSET, rect.bottom() - 1.0),
    );
    let mut row = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    row.set_clip_rect(inner.intersect(ui.clip_rect()));
    row.spacing_mut().item_spacing = vec2(BAND_GROUP_GAP, 0.0);

    let mut on = checks_transients(limits.as_ref());
    if check_control(&mut row, "Check each transient", &mut on, true)
        .on_hover_text(HOVER_CHECK_EACH)
        .changed()
    {
        switch(limits, on);
    }
    let mut idle = starting_limits();
    let setup = limits.as_mut().unwrap_or(&mut idle);
    row.add_enabled_ui(on, |row| {
        row.spacing_mut().item_spacing = vec2(BAND_GROUP_GAP, 0.0);
        threshold(row, "Warning at", &mut setup.warning_percent, HOVER_WARNING);
        threshold(
            row,
            "Critical at",
            &mut setup.critical_percent,
            HOVER_CRITICAL,
        );
        let _ = check_control(
            row,
            "Import model ratings",
            &mut setup.import_model_voltage_ratings,
            on,
        )
        .on_hover_text(HOVER_RATINGS);
    });
}

/// A threshold: its words, then its field with the percent sign muted inside.
fn threshold(ui: &mut Ui, label: &str, value: &mut String, hover: &str) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(CHECK_GAP, 0.0);
        words(ui, label);
        let _ = drafts::text_field(ui, label, |ui| {
            mono_input_with_unit(ui, label, value, THRESHOLD_W, Some("%"))
        })
        .on_hover_text(hover);
    });
}

/// A label's words, a control tall, in the field labels' face.
fn words(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, t.color.text_dim);
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x, t.metrics.ctl_h), Sense::hover());
    ui.painter().galley(
        pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        t.color.text_dim,
    );
}

/// A check box and its words, a control tall: a click on either flips it.
fn check_control(ui: &mut Ui, label: &str, value: &mut bool, enabled: bool) -> Response {
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let ink = if enabled {
        t.color.text
    } else {
        t.color.text_faint
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, ink);
    let width = CHECK_BOX_SIDE + CHECK_GAP + galley.size().x;
    let (rect, mut response) = ui.allocate_exact_size(
        vec2(width, t.metrics.ctl_h),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    let on = *value;
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, on, label));
    let mark = Rect::from_center_size(
        pos2(rect.left() + CHECK_BOX_SIDE * 0.5, rect.center().y),
        vec2(CHECK_BOX_SIDE, CHECK_BOX_SIDE),
    );
    paint_check_box(
        ui.painter(),
        mark,
        CheckState::from(on),
        enabled,
        response.hovered(),
    );
    ui.painter().galley(
        pos2(
            mark.right() + CHECK_GAP,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        ink,
    );
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// The rules table, and the selected scoped rule's terms under it.
fn rules(
    ui: &mut Ui,
    limits: &mut Option<SoaDialogState>,
    request: Option<BarRequest>,
    typed: (QuantityPresentationPolicy, UiNumberLocale),
) {
    let enabled = checks_transients(limits.as_ref());
    let mut idle = starting_limits();
    let setup = limits.as_mut().unwrap_or(&mut idle);
    let memory = egui::Id::new(RULES_TABLE);
    let mut state = ui
        .data(|data| data.get_temp::<TableState>(memory))
        .unwrap_or_default();
    let mut open = ui.data(|data| data.get_temp::<OpenCell>(memory.with("cell")));

    match request.filter(|_| enabled) {
        Some(BarRequest::AddRule) => {
            setup.rules.push(SoaRuleDraft::default());
            let row = DEFAULTS.len() + setup.rules.len() - 1;
            state.select(
                row,
                Some(RowKey::from(format!("rule-{}", setup.rules.len() - 1))),
            );
            open = None;
        }
        Some(BarRequest::RemoveRule) => {
            if let Some(rule) = state
                .selected_row()
                .and_then(|row| row.checked_sub(DEFAULTS.len()))
                .filter(|rule| *rule < setup.rules.len())
            {
                setup.rules.remove(rule);
                state.selection = None;
                open = None;
            }
        }
        None => {}
    }
    let count = DEFAULTS.len() + setup.rules.len();
    let keys = (0..count)
        .map(|row| match DEFAULTS.get(row) {
            Some((name, _)) => RowKey::from(*name),
            None => RowKey::from(format!("rule-{}", row - DEFAULTS.len())),
        })
        .collect::<Vec<_>>();

    let checks = [
        setup.check_vgs_max,
        setup.check_vds_max,
        setup.check_vbe_max,
        setup.check_vce_max,
    ]
    .into_iter()
    .chain(setup.rules.iter().map(|rule| rule.enabled))
    .collect::<Vec<_>>();
    let head_state = if checks.iter().all(|on| *on) {
        CheckState::On
    } else if checks.iter().any(|on| *on) {
        CheckState::Mixed
    } else {
        CheckState::Off
    };
    let columns = [
        // Fixed at its head's width, the box and "On", so the rule names
        // start beside the boxes rather than across a share of spare width.
        Column::words("On", ON_WIDTH)
            .checks(head_state)
            .unsortable()
            .tooltip(HOVER_ON),
        Column::name("Rule", 180.0).unsortable().tooltip(HOVER_RULE),
        Column::number("Limit", 110.0)
            .unsortable()
            .tooltip(HOVER_LIMIT),
        Column::name("Devices", 200.0)
            .unsortable()
            .tooltip(HOVER_DEVICES),
        Column::name("Models", 200.0)
            .unsortable()
            .tooltip(HOVER_MODELS),
    ];
    let selected = state
        .selected_row()
        .and_then(|row| row.checked_sub(DEFAULTS.len()))
        .filter(|rule| *rule < setup.rules.len());
    let t = Tokens::get(ui.ctx());
    let heights = LineHeights::standard(&t);
    let natural = heights.head + count as f32 * heights.row + 1.0;
    let table_height = if selected.is_some() {
        natural.min(ui.available_height() * 0.45)
    } else {
        ui.available_height()
    };
    let editor = open
        .as_mut()
        .filter(|cell| cell.row < count)
        .map(|cell| CellEditor {
            row: cell.row,
            column: cell.column,
            text: &mut cell.text,
            focus: std::mem::take(&mut cell.focus),
        });
    let rows_view = &*setup;
    let response = ui
        .add_enabled_ui(enabled, |ui| {
            DataTable::new(RULES_TABLE, &columns, count)
                .state(&mut state)
                .keys(&keys)
                .standard_rows()
                .ends_on_rule()
                .max_height(table_height)
                .editing(editor)
                .show(ui, |row| row_cells(rows_view, row))
        })
        .inner;

    if let Some((row, on)) = response
        .checked
        .filter(|_| response.checked_column.is_none_or(|column| column == ON))
    {
        set_check(setup, row, on);
    }
    if let Some((_, on)) = response.checked_all {
        for row in 0..count {
            set_check(setup, row, on);
        }
    }
    if response.delete
        && let Some(rule) = selected
    {
        setup.rules.remove(rule);
        state.selection = None;
    }
    match response.edited {
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some(cell) = open.take()
                && cell.text.trim() != cell.seed.trim()
            {
                apply_cell(setup, &cell, typed);
            }
        }
        Some(EditOutcome::Cancel) => open = None,
        None => {}
    }
    if let Some((row, column)) = response.edit {
        let seed = cell_text(setup, row, column);
        open = Some(OpenCell {
            row,
            column,
            text: seed.clone(),
            seed,
            focus: true,
        });
    }
    ui.data_mut(|data| {
        data.insert_temp(memory, state.clone());
        match &open {
            Some(cell) => {
                data.insert_temp(memory.with("cell"), cell.clone());
            }
            None => data.remove::<OpenCell>(memory.with("cell")),
        }
    });

    let selected = state
        .selected_row()
        .and_then(|row| row.checked_sub(DEFAULTS.len()))
        .filter(|rule| *rule < setup.rules.len());
    if let Some(index) = selected {
        egui::ScrollArea::vertical()
            .id_salt("verify.checks.soa_rule_terms")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    rule_terms(ui, index, &mut setup.rules[index]);
                });
            })
            .noted(ui.ctx());
    }
}

/// One row's cells: a default limit, or a scoped rule.
fn row_cells(setup: &SoaDialogState, row: usize) -> Vec<Cell> {
    if let Some((name, order)) = DEFAULTS.get(row) {
        let (on, value) = default_limit(setup, row);
        let cells = vec![
            Cell::empty().check(on),
            Cell::text(*name).hint(*order),
            limit_cell(value, "V").editable(),
            scope_cell(&setup.devices).editable(),
            scope_cell(&setup.models).editable(),
        ];
        return if on {
            cells
        } else {
            cells.into_iter().map(Cell::dimmed).collect()
        };
    }
    let Some(rule) = setup.rules.get(row - DEFAULTS.len()) else {
        return vec![Cell::empty(); 5];
    };
    let cells = vec![
        Cell::empty().check(rule.enabled),
        Cell::text(rule_name(rule)),
        limit_cell(&rule.max_value, rule_unit(rule)).editable(),
        scope_cell(&rule.devices).editable(),
        scope_cell(&rule.models).editable(),
    ];
    if rule.enabled {
        cells
    } else {
        cells.into_iter().map(Cell::dimmed).collect()
    }
}

fn default_limit(setup: &SoaDialogState, row: usize) -> (bool, &str) {
    match row {
        0 => (setup.check_vgs_max, &setup.max_vgs),
        1 => (setup.check_vds_max, &setup.max_vds),
        2 => (setup.check_vbe_max, &setup.max_vbe),
        _ => (setup.check_vce_max, &setup.max_vce),
    }
}

fn set_check(setup: &mut SoaDialogState, row: usize, on: bool) {
    match row {
        0 => setup.check_vgs_max = on,
        1 => setup.check_vds_max = on,
        2 => setup.check_vbe_max = on,
        3 => setup.check_vce_max = on,
        _ => {
            if let Some(rule) = setup.rules.get_mut(row - DEFAULTS.len()) {
                rule.enabled = on;
            }
        }
    }
}

/// What a scoped rule is called where its terms are edited: what it scopes
/// and the quantity it limits, "M1 \u{b7} Id", or the quantity alone for a
/// rule that scopes every device.
fn rule_title(rule: &SoaRuleDraft) -> String {
    let scope = [rule.devices.trim(), rule.models.trim()]
        .into_iter()
        .find(|names| !names.is_empty());
    match scope {
        Some(names) => format!("{names} \u{b7} {}", rule_name(rule)),
        None => rule_name(rule).to_owned(),
    }
}

fn rule_name(rule: &SoaRuleDraft) -> &'static str {
    SoaRuleDraft::PARAMETER_LABELS
        .get(rule.parameter)
        .copied()
        .unwrap_or("Unknown quantity")
}

fn rule_unit(rule: &SoaRuleDraft) -> &'static str {
    if rule.is_power() {
        "W"
    } else if rule.is_temperature() {
        "\u{b0}C"
    } else if rule.is_current() {
        "A"
    } else {
        "V"
    }
}

/// A limit's digits bright and its unit muted, the SI prefix with the unit.
fn limit_cell(value: &str, unit: &str) -> Cell {
    let (digits, unit) = limit_parts(value, unit);
    Cell::runs(vec![
        TextRun::Value(digits),
        TextRun::Muted(format!(" {unit}")),
    ])
}

/// A limit as written, split into its digits and its unit with the SI
/// prefix joined to the unit: "20m" amperes reads "20 mA", in the prefix's
/// reader spelling ("u" is µ, "meg" is M). The digits stay as typed. Text
/// that does not read as a value stays whole before the bare unit, and so
/// does a prefixed temperature, which no reader writes.
pub(super) fn limit_parts(value: &str, unit: &str) -> (String, String) {
    let written = value.trim();
    let digits = written.trim_end_matches(char::is_alphabetic).trim_end();
    let prefix = match written[digits.len()..].trim().to_lowercase().as_str() {
        "" => "",
        "t" | "tera" => "T",
        "g" | "gig" | "giga" => "G",
        "meg" | "mega" | "x" => "M",
        "k" | "kilo" => "k",
        "m" | "milli" => "m",
        "u" | "micro" | "\u{b5}" => "\u{b5}",
        "n" | "nano" => "n",
        "p" | "pico" => "p",
        "f" | "femto" => "f",
        _ => return (written.to_owned(), unit.to_owned()),
    };
    let reads =
        !digits.is_empty() && rspice_simulation_contract::options::parse_si_value(written).is_ok();
    if !reads || (unit == "\u{b0}C" && !prefix.is_empty()) {
        return (written.to_owned(), unit.to_owned());
    }
    (digits.to_owned(), format!("{prefix}{unit}"))
}

/// A scope's names, or "All" faint where it names none.
fn scope_cell(names: &str) -> Cell {
    if names.trim().is_empty() {
        Cell::faint("All")
    } else {
        Cell::text(names.trim())
    }
}

/// What an opened cell starts holding: the field as written.
fn cell_text(setup: &SoaDialogState, row: usize, column: usize) -> String {
    let rule = row
        .checked_sub(DEFAULTS.len())
        .and_then(|rule| setup.rules.get(rule));
    match (column, rule) {
        (LIMIT, Some(rule)) => rule.max_value.clone(),
        (LIMIT, None) => default_limit(setup, row).1.to_owned(),
        (DEVICES, Some(rule)) => rule.devices.clone(),
        (DEVICES, None) => setup.devices.clone(),
        (MODELS, Some(rule)) => rule.models.clone(),
        (MODELS, None) => setup.models.clone(),
        _ => String::new(),
    }
}

/// Write a committed cell back into the limits. A limit that does not read
/// stays as it was typed, and is refused under the table.
fn apply_cell(
    setup: &mut SoaDialogState,
    cell: &OpenCell,
    (policy, locale): (QuantityPresentationPolicy, UiNumberLocale),
) {
    let text = if cell.column == LIMIT {
        typed_quantity(&cell.text, StatedUnit::of("V"), policy, locale)
            .unwrap_or_else(|_| cell.text.trim().to_owned())
    } else {
        cell.text.trim().to_owned()
    };
    let field = match (cell.column, cell.row.checked_sub(DEFAULTS.len())) {
        (LIMIT, None) => match cell.row {
            0 => &mut setup.max_vgs,
            1 => &mut setup.max_vds,
            2 => &mut setup.max_vbe,
            _ => &mut setup.max_vce,
        },
        (DEVICES, None) => &mut setup.devices,
        (MODELS, None) => &mut setup.models,
        (column, Some(rule)) => {
            let Some(rule) = setup.rules.get_mut(rule) else {
                return;
            };
            match column {
                LIMIT => &mut rule.max_value,
                DEVICES => &mut rule.devices,
                MODELS => &mut rule.models,
                _ => return,
            }
        }
        _ => return,
    };
    *field = text;
}

/// The selected scoped rule's terms beyond its row: what it measures, how
/// long an excursion must last to count, and, where the quantity has them,
/// intrinsic voltage, power derating and rated curves.
fn rule_terms(ui: &mut Ui, index: usize, rule: &mut SoaRuleDraft) {
    ui.push_id(("soa-rule-terms", index), |ui| {
        rspice_ui_kit::panels::section_header_words(ui, &rule_title(rule), None);
        term_row(ui, "Quantity", |ui| {
            let options = SoaRuleDraft::PARAMETER_LABELS.map(str::to_owned);
            if let Some(picked) = select(
                ui,
                "verify.checks.soa_rule_quantity",
                "Quantity",
                rule_name(rule),
                &options,
                ui.available_width(),
            ) {
                rule.parameter = picked;
            }
        });
        text_term(
            ui,
            "Counts after",
            &mut rule.minimum_duration,
            Some("s"),
            "Blank: every excursion counts. With a time, a shorter excursion stays a warning.",
        );
        let timed = !rule.minimum_duration.trim().is_empty();
        check_term(
            ui,
            "Accumulate excursions",
            &mut rule.cumulative_duration,
            timed,
        );
        if timed && rule.cumulative_duration {
            text_term(
                ui,
                "Recovery time constant",
                &mut rule.recovery_time,
                Some("s"),
                "Blank keeps all exposure; a time constant lets it decay between excursions.",
            );
        }
        if rule.is_voltage() {
            check_term(
                ui,
                "Observe intrinsic voltage",
                &mut rule.intrinsic_voltage,
                true,
            );
        }
        if rule.is_power() {
            check_term(ui, "Derate with temperature", &mut rule.derate_power, true);
            if rule.derate_power {
                text_term(
                    ui,
                    "Full power up to",
                    &mut rule.derating_temperature_celsius,
                    Some("\u{b0}C"),
                    "Full rated power applies through this temperature.",
                );
                text_term(
                    ui,
                    "Power reduction",
                    &mut rule.derating_watts_per_kelvin,
                    Some("W/\u{b0}C"),
                    "Allowed power falls at this rate above it, down to zero.",
                );
            }
        }
        if rule.supports_current_envelope() {
            envelope_terms(ui, &mut rule.current_envelope);
        }
        ui.add_space(FORM_ROW_GAP);
    });
}

/// A rule's rated current/voltage curves.
fn envelope_terms(ui: &mut Ui, draft: &mut SoaEnvelopeDraft) {
    check_term(ui, "Rated SOA curves", &mut draft.enabled, true);
    if !draft.enabled {
        return;
    }
    text_term(
        ui,
        "Curve source",
        &mut draft.source,
        None,
        "Where the curves come from, as the datasheet names it.",
    );
    text_term(
        ui,
        "Rated conditions",
        &mut draft.conditions,
        None,
        "The case temperature and duty the curves are rated for.",
    );
    text_term(
        ui,
        "Voltage columns",
        &mut draft.voltages,
        Some("V"),
        "Increasing from zero, separated by spaces or commas.",
    );
    text_term(
        ui,
        "DC current row",
        &mut draft.dc_currents,
        Some("A"),
        "One value per voltage column; blank when the datasheet has no DC curve.",
    );
    text_term(
        ui,
        "Selected pulse width",
        &mut draft.pulse_width,
        Some("s"),
        "Blank uses the DC row; a pulse width must cover the checked window.",
    );
    check_term(
        ui,
        "Logarithmic interpolation",
        &mut draft.logarithmic_voltage,
        true,
    );
    check_term(
        ui,
        "Interpolate pulse widths",
        &mut draft.interpolate_pulses,
        true,
    );
    let mut remove = None;
    for (index, pulse) in draft.pulses.iter_mut().enumerate() {
        ui.push_id(("soa-pulse-curve", index), |ui| {
            text_term(
                ui,
                &format!("Pulse {} width", index + 1),
                &mut pulse.duration,
                Some("s"),
                "Pulse curves run from the shortest to the longest.",
            );
            text_term(
                ui,
                &format!("Pulse {} current row", index + 1),
                &mut pulse.currents,
                Some("A"),
                "One value per voltage column, no higher than a shorter pulse's.",
            );
            term_row(ui, "", |ui| {
                if Button::new("Remove pulse curve").show(ui).clicked() {
                    remove = Some(index);
                }
            });
        });
    }
    if let Some(index) = remove {
        draft.pulses.remove(index);
    }
    term_row(ui, "", |ui| {
        if Button::new("Add pulse curve").show(ui).clicked() {
            draft.pulses.push(Default::default());
        }
    });
}

/// One term: its words in the left column, its control in the right, a
/// control tall and [`FORM_ROW_GAP`] under the row above.
fn term_row<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    ui.add_space(FORM_ROW_GAP);
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), t.metrics.ctl_h), Sense::hover());
    let label_left = rect.left() + TABLE_EDGE_INSET;
    ui.painter().text(
        pos2(label_left, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_dim,
    );
    let field = Rect::from_min_max(
        pos2(label_left + TERM_LABEL_W, rect.top()),
        pos2(rect.right() - TABLE_EDGE_INSET, rect.bottom()),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(field)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.set_clip_rect(field.intersect(ui.clip_rect()));
    add(&mut child)
}

fn text_term(ui: &mut Ui, label: &str, value: &mut String, unit: Option<&str>, hover: &str) {
    term_row(ui, label, |ui| {
        let _ = drafts::text_field(ui, label, |ui| {
            let width = ui.available_width();
            match unit {
                Some(_) => drafts::value_text(ui, label, value, |ui, text| {
                    mono_input_with_unit(ui, label, text, width, unit)
                }),
                None => mono_input_with_unit(ui, label, value, width, None),
            }
        })
        .on_hover_text(hover);
    });
}

fn check_term(ui: &mut Ui, label: &str, value: &mut bool, enabled: bool) {
    term_row(ui, "", |ui| {
        let _ = check_control(ui, label, value, enabled);
    });
}
