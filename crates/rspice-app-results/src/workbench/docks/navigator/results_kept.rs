//! The calculator's kept expressions, on the data browser's Expressions tab.
//!
//! Keep on the calculator's bar gives an expression a name; it stands here
//! under that name, beside the expressions the strips draw. A press puts it
//! in the calculator, and its menu plots it, copies it, renames it or removes
//! it.

use egui::Ui;

use super::results_tree::BrowserQuery;
use crate::workbench::app_state::session::calculator::{CalculatorPanel, PlotInto};
use crate::workbench::documents::result_document::{ResultsParts, expression_plot_refusal};
use crate::workbench::results::calculator::plot_expression;
use rspice_results::result_presentation::KeptExpression;
use rspice_ui_kit::widgets::table::{Cell, Column, DataTable, RowKey, TableState, fitted_width};

/// The narrowest the expressions are drawn beside their names.
const EXPRESSION_LEAST: f32 = 120.0;

/// The kept expressions `query` names, by their name or their text, in the
/// order they were kept.
pub(super) fn matching(state: &ResultsParts<'_>, query: &BrowserQuery) -> Vec<KeptExpression> {
    state
        .results
        .kept_expressions
        .iter()
        .filter(|kept| query.matches_name(&kept.name) || query.matches_name(&kept.text))
        .cloned()
        .collect()
}

/// Draw `kept`, and take what the reader does with one.
pub(super) fn show(ui: &mut Ui, state: &mut ResultsParts<'_>, kept: &[KeptExpression]) {
    if kept.is_empty() {
        return;
    }
    let rows: Vec<[Cell; 2]> = kept
        .iter()
        .map(|kept| {
            [
                Cell::text(kept.name.clone()),
                Cell::code(kept.text.clone()).hint("Put it in the calculator"),
            ]
        })
        .collect();
    let columns = [
        Column::words(
            "Kept as",
            fitted_width(ui, "Kept as", rows.iter().map(|row| &row[0])),
        ),
        Column::name("Expression", EXPRESSION_LEAST),
    ];
    const ID: &str = "rspice.results.kept-expressions";
    let state_id = egui::Id::new(ID);
    let mut table = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let keys: Vec<RowKey> = kept
        .iter()
        .map(|kept| RowKey::Text(kept.name.clone()))
        .collect();
    let response = DataTable::new(ID, &columns, rows.len())
        .keys(&keys)
        .state(&mut table)
        .show(ui, |index| rows[index].to_vec());
    ui.data_mut(|data| data.insert_temp(state_id, table));
    if let Some(pressed) = response
        .clicked
        .or(response.activate)
        .and_then(|index| kept.get(index))
    {
        let text = pressed.text.clone();
        state.calculator.take_up(ui.ctx(), text);
        state.workbench.show_calculator_page();
    }
    rspice_results_ui::presentation::table_row_menu(
        ui,
        "kept-expressions",
        response.context_menu,
        |ui, row| {
            if let Some(kept) = kept.get(row) {
                row_menu(ui, state, kept);
            }
        },
    );
}

/// Give the expression kept as `name` the name `typed`, and read it by that
/// name in the calculator.
pub(super) fn rename(state: &mut ResultsParts<'_>, name: &str, typed: &str) -> Result<(), String> {
    let given = state.results.rename_kept_expression(name, typed)?;
    let simulation = &state.model.simulation;
    state.calculator.rename_kept(name, &given, simulation);
    Ok(())
}

/// What a kept expression's menu does with it.
fn row_menu(ui: &mut Ui, state: &mut ResultsParts<'_>, kept: &KeptExpression) {
    let refusal = expression_plot_refusal(state.results_reads());
    let plot = ui.add_enabled(refusal.is_none(), egui::Button::new("Plot"));
    let plot = match refusal {
        Some(refusal) => plot.on_disabled_hover_text(refusal),
        None => plot,
    };
    if plot.clicked() {
        // What the calculator holds stays as it is.
        let mut panel = CalculatorPanel::new();
        panel.expression.clone_from(&kept.text);
        plot_expression(&mut panel, state, PlotInto::Pane);
        ui.close();
    }
    if ui.button("Copy").clicked() {
        ui.ctx().copy_text(kept.text.clone());
        ui.close();
    }
    ui.separator();
    let renamed = super::results_runs::menu_entry(
        ui,
        egui::Id::new(("rspice.results.kept-name", &kept.name)),
        ("Name", "The name another expression reads it by"),
        &kept.name,
        160.0,
        |typed| rename(state, &kept.name, typed),
    );
    if renamed.is_some() {
        ui.close();
        return;
    }
    if ui.button("Remove").clicked() {
        state
            .results
            .kept_expressions
            .retain(|held| held.name != kept.name);
        ui.close();
    }
}
