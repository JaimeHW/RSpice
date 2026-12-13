//! The dialog that asks what each column of a table of points holds, where
//! its headings do not tell the columns apart.

use egui::{Context, Rect, Stroke, Ui, WidgetInfo, WidgetType, pos2, vec2};
use rspice_simulation::model_curves::units_of;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize, PAGE_BAR_GAP, band_header, select,
    select_width,
};
use rspice_ui_kit::panels::elide_text;

use super::columns::{Bench, Columns, Given, Holds};
use super::table::Table;

/// How much of the dialog's width the headings and the values take; what the
/// columns hold has the rest.
const HEADINGS: f32 = 0.32;
const VALUES: f32 = 0.3;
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
            Some(file) => format!("What each column of {file} holds"),
            None => "What each pasted column holds".to_owned(),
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

    fn body(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        let t = Tokens::get(ui.ctx());
        let width = ui.available_width();
        let edges = [0.0, HEADINGS, HEADINGS + VALUES].map(|share| (width * share).round());
        let several = self.table.blocks.len() > 1;
        let choices = self.bench.choices();
        let options = choices
            .iter()
            .map(|holds| name_of(*holds, &self.bench))
            .collect::<Vec<_>>();
        let holds_width = select_width(ui, &options);
        let words = |ui: &Ui, row: Rect, at: usize, text: &str, font: egui::FontId, ink| {
            let left = row.left() + edges[at] + DIALOG_BODY_INSET;
            let room = edges[at + 1] - edges[at] - 2.0 * DIALOG_BODY_INSET;
            let shown = elide_text(ui, text, &font, room);
            let galley = ui.painter().layout_no_wrap(shown, font, ink);
            let at = pos2(left, row.center().y - galley.size().y * 0.5);
            ui.painter().galley(at, galley, ink);
        };
        // Each row reads as its column's heading, the first values as its value.
        let row = |ui: &mut Ui, height: f32, name: &str, value: &str| {
            let (row, response) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
            response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, name));
            ui.ctx()
                .accesskit_node_builder(response.id, |node| node.set_value(value));
            let rule = Stroke::new(1.0, t.color.border);
            ui.painter().hline(row.x_range(), row.bottom() - 0.5, rule);
            for edge in &edges[1..] {
                ui.painter()
                    .vline(row.left() + edge - 0.5, row.y_range(), rule);
            }
            row
        };
        let mut block = None;
        for column in &mut self.columns.columns {
            if block != Some(column.block) {
                block = Some(column.block);
                if several {
                    band_header(ui, &format!("Table {}", column.block + 1), None);
                }
                let head = row(ui, t.metrics.row_h, "Column", "Values, Holds");
                let font = || theme::sans(tokens::FS_0, FontWeight::Medium);
                for (at, text) in ["Column", "Values"].into_iter().enumerate() {
                    words(ui, head, at, text, font(), t.color.text_dim);
                }
                ui.painter().text(
                    pos2(head.left() + edges[2] + DIALOG_BODY_INSET, head.center().y),
                    egui::Align2::LEFT_CENTER,
                    "Holds",
                    font(),
                    t.color.text_dim,
                );
            }
            let values = {
                let block = &self.table.blocks[column.block];
                let cells = block.rows.iter().map(|row| block.cell(row, column.at));
                let filled = cells.filter(|cell| !cell.is_empty()).take(FIRST);
                filled.collect::<Vec<_>>().join(", ")
            };
            let height = t.metrics.ctl_h + 2.0 * t.metrics.bar_pad;
            let line = row(ui, height, &column.title, &values);
            let name = theme::sans(tokens::FS_1, FontWeight::Medium);
            words(ui, line, 0, &column.title, name, t.color.text);
            let figures = theme::mono(tokens::FS_1, FontWeight::Regular);
            words(ui, line, 1, &values, figures, t.color.text_dim);
            let room = Rect::from_min_max(
                pos2(line.left() + edges[2] + DIALOG_BODY_INSET, line.top()),
                pos2(line.right() - DIALOG_BODY_INSET, line.bottom() - 1.0),
            );
            let layout = egui::Layout::left_to_right(egui::Align::Center);
            let mut controls = ui.new_child(egui::UiBuilder::new().max_rect(room).layout(layout));
            controls.spacing_mut().item_spacing.x = PAGE_BAR_GAP;
            let id = (column.block, column.at);
            let picked = select(
                &mut controls,
                &format!("workbench.models.datasheet.holds.{id:?}"),
                &format!("What {} holds", column.title),
                &name_of(column.holds, &self.bench),
                &options,
                holds_width,
            );
            if let Some(holds) = picked.and_then(|picked| choices.get(picked)) {
                column.hold(*holds, &self.bench);
            }
            let units = self
                .bench
                .quantity(column.holds)
                .map_or_else(Vec::new, |quantity| units_of(quantity.unit));
            if units.len() > 1 {
                let options = units
                    .iter()
                    .map(|unit| (*unit).to_owned())
                    .collect::<Vec<_>>();
                let width = select_width(&controls, &options);
                let picked = select(
                    &mut controls,
                    &format!("workbench.models.datasheet.unit.{id:?}"),
                    &format!("Unit of {}", column.title),
                    column.unit,
                    &options,
                    width,
                );
                if let Some(unit) = picked.and_then(|picked| units.get(picked)) {
                    column.unit = unit;
                }
            }
        }
    }
}

fn name_of(holds: Holds, bench: &Bench) -> String {
    bench
        .quantity(holds)
        .map_or_else(|| "Not used".to_owned(), |quantity| bench.shown(quantity))
}
