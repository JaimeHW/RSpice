//! The calculator's kept expressions, on the data browser's Expressions tab.
//!
//! Keep on the calculator's bar gives an expression a name; it stands here
//! under that name, beside the expressions the strips draw. A press puts it
//! in the calculator, and its menu plots it, copies it, renames it or removes
//! it.

use egui::Ui;

use super::results_tree::BrowserQuery;
use crate::workbench::app_state::session::calculator::{CalculatorPanel, PlotInto};
use crate::workbench::documents::result_document::{
    ResultsParts, expression_plot_refusal, view_edits,
};
use crate::workbench::results::calculator::plot_expression;
use rspice_results::result_presentation::KeptExpression;
use rspice_ui_kit::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, TableState, fitted_width,
};

/// The table, and where its state is kept.
const TABLE: &str = "rspice.results.kept-expressions";

/// The narrowest the expressions are drawn beside their names.
const EXPRESSION_LEAST: f32 = 120.0;

/// The narrowest the names are drawn while one is typed.
const NAME_FIELD_LEAST: f32 = 112.0;

/// A kept expression's new name, being typed in its row.
#[derive(Clone, Default)]
struct Rename {
    /// The name it is kept under.
    from: String,
    text: String,
    /// Set for the frame the field opens.
    focus: bool,
    /// The name last refused here, and why.
    refused: Option<(String, String)>,
}

impl Rename {
    fn of(name: &str) -> Self {
        Self {
            from: name.to_owned(),
            text: name.to_owned(),
            focus: true,
            refused: None,
        }
    }

    fn id() -> egui::Id {
        egui::Id::new((TABLE, "rename"))
    }

    /// Open the field in the row of `name`.
    fn start(ctx: &egui::Context, name: &str) {
        ctx.data_mut(|data| data.insert_temp(Self::id(), Self::of(name)));
    }

    /// Why the name was refused, while the field still holds it.
    fn refusal(&self) -> Option<String> {
        self.refused
            .as_ref()
            .filter(|(text, _)| *text == self.text)
            .map(|(_, reason)| reason.clone())
    }
}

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
    let mut rename = ui.data_mut(|data| data.remove_temp::<Rename>(Rename::id()));
    let renaming = rename
        .as_ref()
        .and_then(|rename| kept.iter().position(|kept| kept.name == rename.from));
    let names = fitted_width(ui, "Kept as", rows.iter().map(|row| &row[0]));
    let columns = [
        Column::words(
            "Kept as",
            if renaming.is_some() {
                names.max(NAME_FIELD_LEAST)
            } else {
                names
            },
        ),
        Column::name("Expression", EXPRESSION_LEAST),
    ];
    let state_id = egui::Id::new(TABLE);
    let mut table = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let keys: Vec<RowKey> = kept
        .iter()
        .map(|kept| RowKey::Text(kept.name.clone()))
        .collect();
    let refusal = rename.as_ref().and_then(Rename::refusal);
    let editor = renaming
        .zip(rename.as_mut())
        .map(|(row, rename)| CellEditor {
            row,
            column: 0,
            text: &mut rename.text,
            focus: std::mem::take(&mut rename.focus),
        });
    let response = DataTable::new(TABLE, &columns, rows.len())
        .keys(&keys)
        .state(&mut table)
        .editing(editor)
        .editor_refusal(refusal.as_deref())
        .show(ui, |index| rows[index].to_vec());
    if let Some((mut typed, EditOutcome::Commit | EditOutcome::Left)) =
        response.take_closed(&mut rename)
    {
        match view_edits::rename_kept_expression(state, &typed.from, &typed.text) {
            Ok(given) => {
                // A selected row stays selected under its new name.
                let selected = table.selected_row().filter(|row| Some(*row) == renaming);
                if let Some(row) = selected {
                    table.select(row, Some(RowKey::Text(given)));
                }
            }
            Err(reason) => {
                typed.refused = Some((typed.text.clone(), reason));
                typed.focus = true;
                rename = Some(typed);
            }
        }
    }
    let named = response.rename.or_else(|| f2_from_calculator(ui, &table));
    if let Some(named) = named.and_then(|row| kept.get(row)) {
        rename = Some(Rename::of(&named.name));
    }
    ui.data_mut(|data| data.insert_temp(state_id, table));
    // One whose expression is no longer listed is dropped.
    if let Some(rename) = rename
        && (renaming.is_some() || named.is_some())
    {
        ui.data_mut(|data| data.insert_temp(Rename::id(), rename));
    }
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

/// The selected row, when F2 was pressed with the keyboard where the press
/// that selected the row put it: in the calculator's field, or nowhere once
/// the calculator has been closed.
fn f2_from_calculator(ui: &Ui, table: &TableState) -> Option<usize> {
    let row = table.selected_row()?;
    let held = ui.memory(|memory| memory.focused());
    let ours = held.is_none_or(|held| held == CalculatorPanel::expression_id());
    let pressed =
        ours && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F2));
    pressed.then_some(row)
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
    if ui
        .add(egui::Button::new("Rename").shortcut_text("F2"))
        .on_hover_text("The name another expression reads it by")
        .clicked()
    {
        Rename::start(ui.ctx(), &kept.name);
        ui.close();
    }
    if ui.button("Remove").clicked() {
        state
            .results
            .kept_expressions
            .retain(|held| held.name != kept.name);
        ui.close();
    }
}
