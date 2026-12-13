//! The dialog that asks what each column of a table of points holds, where
//! its headings do not tell the columns apart.

use egui::{Context, Ui};
use rspice_simulation::model_curves::units_of;

use crate::ui::widgets::{Dialog, DialogChoice, DialogSize, SettingGrid, band_header, select};

use super::columns::{Bench, Columns, Given, Holds};
use super::table::Table;

/// The narrowest the headings' column is, so a column's first values have
/// room under its heading.
const LABEL_LEAST: f32 = 160.0;
/// How many of a column's values are shown: enough to know it by.
const FIRST: usize = 3;

/// A table whose columns the reader is asked about.
#[derive(Debug, Clone)]
pub(super) struct Choose {
    pub(super) table: Table,
    pub(super) columns: Columns,
    pub(super) bench: Bench,
    /// The file it was read from; none where it was pasted.
    pub(super) file: Option<String>,
}

/// How the dialog was left.
pub(super) enum Chosen {
    Open,
    Cancelled,
    Given(Given),
}

impl Choose {
    pub(super) fn show(&mut self, ctx: &Context) -> Chosen {
        let given = self.columns.given(&self.table, &self.bench);
        let title = match &self.file {
            Some(file) => format!("Choose what each column of {file} holds"),
            None => "Choose what each pasted column holds".to_owned(),
        };
        let mut dialog = Dialog::new(title, "Add points")
            .description(
                "The headings do not say which quantity each column holds. Say what each one \
                 holds, and its numbers are read as datasheet points.",
            )
            .size(DialogSize::CommandFormColumns)
            .flush_body()
            .overlay_scrollbar()
            .primary_enabled(given.is_ok())
            .ghost("Cancel");
        if let Err(refusal) = &given {
            dialog = dialog.hint(refusal.clone());
        }
        match (dialog.show(ctx, |ui| self.body(ui)), given) {
            (DialogChoice::None | DialogChoice::Secondary, _) => Chosen::Open,
            (DialogChoice::Primary, Ok(given)) => Chosen::Given(given),
            (DialogChoice::Primary, Err(_)) => Chosen::Open,
            (DialogChoice::Ghost | DialogChoice::Cancelled, _) => Chosen::Cancelled,
        }
    }

    /// One row a column, on the grid a dialog states its choices on: the
    /// column's heading with its first values under it, and one select of
    /// what it holds, its quantity and unit together.
    fn body(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        let choices = self.choices();
        let options = choices
            .iter()
            .map(|(holds, unit)| self.name_of(*holds, unit))
            .collect::<Vec<_>>();
        let titles = self
            .columns
            .columns
            .iter()
            .map(|column| column.title.as_str())
            .collect::<Vec<_>>();
        let grid = SettingGrid::new(ui, &titles, LABEL_LEAST);
        let width = grid.control_width(ui);
        let several = self.table.blocks.len() > 1;
        let mut block = None;
        for column in &mut self.columns.columns {
            if several && block != Some(column.block) {
                block = Some(column.block);
                band_header(ui, &format!("Table {}", column.block + 1), None);
            }
            let first = {
                let block = &self.table.blocks[column.block];
                let cells = block.rows.iter().map(|row| block.cell(row, column.at));
                let filled = cells.filter(|cell| !cell.is_empty()).collect::<Vec<_>>();
                let mut first = filled.iter().take(FIRST).copied().collect::<Vec<_>>();
                if filled.len() > FIRST {
                    first.push("\u{2026}");
                }
                first.join(", ")
            };
            let held = choices
                .iter()
                .position(|(holds, unit)| *holds == column.holds && *unit == column.unit)
                .or_else(|| choices.iter().position(|(holds, _)| *holds == column.holds))
                .unwrap_or(choices.len() - 1);
            let id = (column.block, column.at);
            let picked = grid.row(ui, &column.title, Some(&first), |ui| {
                select(
                    ui,
                    &format!("workbench.models.datasheet.holds.{id:?}"),
                    &format!("What {} holds", column.title),
                    &options[held],
                    &options,
                    width,
                )
            });
            if let Some((holds, unit)) = picked.and_then(|picked| choices.get(picked)) {
                column.hold(*holds, &self.bench);
                if !unit.is_empty() {
                    column.unit = unit;
                }
            }
        }
    }

    /// What a column can hold, each quantity in each of its units, the one
    /// the bench lists its points in first, and last that it is not used.
    fn choices(&self) -> Vec<(Holds, &'static str)> {
        let mut choices = Vec::new();
        for holds in self.bench.choices() {
            let Some(quantity) = self.bench.quantity(holds) else {
                choices.push((holds, ""));
                continue;
            };
            let listed = self.bench.unit_of(holds);
            let units = units_of(quantity.unit);
            let others = units
                .into_iter()
                .filter(|unit| !unit.is_empty() && *unit != listed);
            choices.extend(
                std::iter::once(listed)
                    .chain(others)
                    .map(|unit| (holds, unit)),
            );
        }
        choices
    }

    /// A choice as the tab's own headings write it: the quantity, with its
    /// unit where it has one.
    fn name_of(&self, holds: Holds, unit: &str) -> String {
        match self.bench.quantity(holds) {
            None => "Not used".to_owned(),
            Some(quantity) if unit.is_empty() => self.bench.shown(quantity),
            Some(quantity) => format!("{} ({unit})", self.bench.shown(quantity)),
        }
    }
}
