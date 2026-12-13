//! How the Datasheet tab is drawn: the bar with the bench's biases and its
//! units, and the table of the points in a band for each curve.

use egui::{Id, Key, Rect, Stroke, Ui, UiBuilder, pos2, vec2};
use rspice_simulation::model_curves::{TEMPERATURE, unit_scale, units_of};
use rspice_ui_kit::panels::PANEL_INSET;
use rspice_ui_kit::plot::paint_marker_swatch;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{
    Align, CELL_PAD, Cell, CellEditor, Column, DataTable, Group, LineHeights, TABLE_EDGE_INSET,
    TextRun, Tone, fitted_standard_width, scroll_room,
};
use crate::ui::widgets::{
    Button, PAGE_BAR_GAP, bar_actions, bar_actions_least, bar_button, compact_height,
    compact_page_bar_height, select, select_width,
};

use super::super::super::model_curves::strip::{self, GROUP_GAP, NAME_GAP, RowSpan, WellRow};
use super::super::editor::{ModelEdit, keep_escape};
use super::columns::Bench;
use super::fit::FitView;
use super::sheet::BenchSheet;
use super::table::number;
use super::{
    BandShown, BarAction, DatasheetView, FitCard, Menu, Place, TABLE_ID, WantedOf, Well, places,
};

/// The column of the rows' numbers, and the least one of values is made.
const NUMBER_WIDTH: f32 = 47.0;
const VALUE_WIDTH: f32 = 72.0;
/// The first of the two columns a point's values stand in.
const X_COLUMN: usize = 1;
/// The side of a band's mark, as the legend draws one.
const MARK_SIDE: f32 = 8.0;
/// The side of the mark a band folds by, as the table draws it.
const FOLD_MARK_SIDE: f32 = 12.0;
const ADD_CURVE: &str = "Add curve";
const OPEN_FILE: &str = "Open CSV file\u{2026}";
const NO_POINTS: &str = "Type points read off the datasheet, or press Ctrl+V to paste rows of \
                         them. They are drawn over the curve.";

/// The table's column for one of a point's two values.
pub(super) const fn column_of(cell: usize) -> usize {
    X_COLUMN + cell
}

/// Which of a point's two values a column holds.
pub(super) fn cell_of(column: usize) -> Option<usize> {
    column.checked_sub(X_COLUMN).filter(|cell| *cell < 2)
}

/// A bias the reader has just finished with: what they typed, and whether
/// they go on from it by the keyboard.
struct Left {
    well: Well,
    text: String,
    onward: bool,
}

impl DatasheetView {
    /// The bar over the table: the biases every curve was taken at and the
    /// unit of each column, spaced as the bias strip beside it is, then what
    /// the tab does, and Fit at the bar's end.
    pub(super) fn bar(
        &mut self,
        ui: &mut Ui,
        edit: &mut ModelEdit,
        card: &FitCard<'_>,
    ) -> Option<BarAction> {
        let t = Tokens::get(ui.ctx());
        let bench = self.listed(edit)?;
        let size = vec2(ui.available_width(), compact_page_bar_height(ui));
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            Stroke::new(1.0, t.color.border),
        );
        let centre = rect.top() + (rect.height() - 1.0) * 0.5;
        let mut left = None;
        let mut unit_picked = None;
        let mut content = ui.new_child(UiBuilder::new().max_rect(rect));
        let mut row = WellRow::new(&mut content, rect.left() + PANEL_INSET, centre);
        for (at, quantity) in bench.bench.plots.conditions.iter().enumerate() {
            let name = bench.bench.shown(*quantity);
            row.name(&name);
            let held = &bench.conditions[at];
            left = self
                .well(&mut row, Well::Condition(at), held, &name)
                .or(left);
            row.unit(quantity.unit);
            row.x += GROUP_GAP;
        }
        for column in unit_columns(&bench.bench) {
            let units = units_of(column.plain);
            if units.len() < 2 {
                continue;
            }
            row.name(&format!("{} in", column.names));
            let label = format!("Unit of {}", column.names);
            let options = units
                .iter()
                .map(|unit| (*unit).to_owned())
                .collect::<Vec<_>>();
            if let Some(picked) = row_select(&mut row, &label, column.unit, &options) {
                unit_picked = Some((column.is_x, column.plain, units[picked]));
            }
            row.x += GROUP_GAP;
        }
        let used = row.x;
        let actions = self.actions(edit, &bench);
        // One group at the bar's right end, from the units on where it does
        // not all fit.
        let width = actions_width(ui, &actions);
        // Fit stands at the bar's end; the tab's own actions fold before it.
        let end = rect.right() - PANEL_INSET;
        let right = match self
            .shown
            .as_ref()
            .map(|shown| (shown.device, shown.fixture))
        {
            Some((device, fixture)) => {
                let text = edit.text.to_string();
                let offered = self.fit.offered(card, &text, &edit.points, device, fixture);
                let usual = FitView::usual(card, &edit.points, device, fixture);
                let refusal = FitView::refusal(card, &edit.points);
                // The tab's actions fold into their More button before the
                // select narrows past it.
                let span = egui::Rangef::new(used + bar_actions_least(ui), end);
                self.fit
                    .bar_end(ui, span, centre, &usual, &offered, refusal)
            }
            None => end,
        };
        let room = Rect::from_min_max(
            pos2((right - width).max(used).min(right), rect.top()),
            pos2(right, rect.bottom() - 1.0),
        );
        let layout = egui::Layout::left_to_right(egui::Align::Center);
        let mut end = ui.new_child(UiBuilder::new().max_rect(room).layout(layout));
        end.spacing_mut().item_spacing.x = PAGE_BAR_GAP;
        end.spacing_mut().interact_size.y = compact_height(&t.metrics);
        let mut asked = None;
        bar_actions(
            &mut end,
            "workbench.models.datasheet.bar",
            &actions,
            |ui, action, place| {
                if bar_button(ui, place, action_label(action), None).clicked() {
                    asked = Some(action);
                }
            },
        );
        if let Some(left) = left {
            self.commit_well(edit, left.well, &left.text);
        }
        if let Some((is_x, plain, unit)) = unit_picked {
            self.change(edit, |bench| {
                if is_x {
                    bench.bench.x_unit = unit;
                } else {
                    bench.set_unit(plain, unit);
                }
            });
        }
        asked
    }

    /// What the bar offers: Add curve once the bench has a curve of the
    /// reader's and takes another, and Open CSV file.
    fn actions(&mut self, edit: &ModelEdit, bench: &BenchSheet) -> Vec<BarAction> {
        let mut actions = vec![BarAction::OpenFile];
        if !self.is_empty(edit) && bench.takes_more_curves() {
            actions.insert(0, BarAction::AddCurve);
        }
        actions
    }

    /// How wide the tab stands with nothing in it cut: its bar with each
    /// control at its own width, and its table with each column as wide as
    /// its values and each band's words, count and error whole. Measured
    /// again only when the points, what they come to or the text change.
    pub(in super::super) fn width_wanted(
        &mut self,
        ui: &Ui,
        edit: &ModelEdit,
        card: &FitCard<'_>,
    ) -> f32 {
        if edit.points_refusal().is_some() {
            return 0.0;
        }
        let Some((sheet, _)) = self.stored(edit) else {
            return 0.0;
        };
        let of = WantedOf {
            text: edit.text.revision(),
            sheet,
            bands: self.bands_shown(edit),
            added: self.added.clone(),
        };
        if let Some((held, width)) = &self.wanted
            && held.is(&of)
        {
            return *width;
        }
        let width = self.listed(edit).map_or(0.0, |bench| {
            let bar = self.bar_wanted(ui, edit, card, &bench);
            bar.max(table_wanted(ui, &bench, &of.bands))
        });
        self.wanted = Some((of, width));
        width
    }

    /// How wide [`Self::bar`] stands with each of its controls at its own
    /// width.
    fn bar_wanted(
        &mut self,
        ui: &Ui,
        edit: &ModelEdit,
        card: &FitCard<'_>,
        bench: &BenchSheet,
    ) -> f32 {
        let mut row = RowSpan::new(ui, PANEL_INSET);
        for (at, quantity) in bench.bench.plots.conditions.iter().enumerate() {
            row.name(&bench.bench.shown(*quantity));
            row.well(&bench.conditions[at]);
            row.unit(quantity.unit);
            row.x += GROUP_GAP;
        }
        for column in unit_columns(&bench.bench) {
            let units = units_of(column.plain);
            if units.len() < 2 {
                continue;
            }
            row.name(&format!("{} in", column.names));
            let options = units
                .iter()
                .map(|unit| (*unit).to_owned())
                .collect::<Vec<_>>();
            row.room(select_width(ui, &options));
            row.x += GROUP_GAP;
        }
        let actions = self.actions(edit, bench);
        let fit = match self
            .shown
            .as_ref()
            .map(|shown| (shown.device, shown.fixture))
        {
            Some((device, fixture)) => {
                let text = edit.text.to_string();
                let offered = self.fit.offered(card, &text, &edit.points, device, fixture);
                let usual = FitView::usual(card, &edit.points, device, fixture);
                FitView::bar_end_width(ui, &usual, offered.len())
            }
            None => 0.0,
        };
        row.x + actions_width(ui, &actions) + fit + PANEL_INSET
    }

    /// The well of one bias, its text kept while it has the keyboard.
    fn well(
        &mut self,
        row: &mut WellRow<'_>,
        well: Well,
        stored: &str,
        label: &str,
    ) -> Option<Left> {
        let typed = self.typing.as_ref().filter(|(held, _)| *held == well);
        let mut text = typed.map_or(stored, |(_, text)| text).to_owned();
        let refused = typed.is_none() && !text.is_empty() && number(&text).is_none();
        if self.focus == Some(well) {
            self.focus = None;
            let ctx = row.ui.ctx();
            ctx.memory_mut(|memory| memory.request_focus(well.id()));
        }
        let response = row.well(well.id(), &mut text, label, refused);
        if response.has_focus() {
            crate::workbench::app_state::report_escape_owner(&response);
            self.typing = Some((well, text.clone()));
        }
        let was_typed = self.typing.as_ref().is_some_and(|(held, _)| *held == well);
        if !was_typed || !strip::taken(&response) {
            return None;
        }
        self.typing = None;
        let (escaped, onward) = row.ui.input(|input| {
            let tab = input.key_pressed(Key::Tab) && !input.modifiers.shift;
            let onward = input.key_pressed(Key::Enter) || tab;
            (input.key_pressed(Key::Escape), onward)
        });
        (!escaped).then_some(Left { well, text, onward })
    }

    /// The table, and what its bands, its cells and its keys asked for.
    /// Returns what the status line says of a well finished in a band.
    pub(super) fn table(&mut self, ui: &mut Ui, edit: &mut ModelEdit) -> Option<String> {
        let t = Tokens::get(ui.ctx());
        let bench = self.listed(edit)?;
        let shown = self.bands_shown(edit);
        let empty = self.is_empty(edit);
        let places = places(&bench);
        let mut open = self.open.take();
        let open_row = open
            .as_ref()
            .and_then(|open| places.iter().position(|place| *place == open.place));
        let columns = columns(ui, &bench.bench);
        let groups = groups(&bench, &shown);

        let mut left = None;
        let mut quantity = None;
        let mut menu = None;
        let mut table = std::mem::take(&mut self.table);
        let reveal = std::mem::take(&mut self.reveal);
        // A row the tab turned to takes the keyboard with it, unless a cell
        // or a well does.
        let turned = reveal && open_row.is_none() && self.focus.is_none();
        let mut band_words = |ui: &mut Ui, at: usize, room: Rect| {
            let pressed = ui.input(|input| input.pointer.secondary_clicked());
            if pressed
                && ui.rect_contains_pointer(room)
                && let Some(pointer) = ui.ctx().pointer_interact_pos()
            {
                menu = Some((Menu::Band(at), pointer));
            }
            self.band_words(ui, &bench, &shown, at, room, &mut left, &mut quantity)
        };
        let height = if empty {
            // The sentence stands under the one row there is.
            let lines = LineHeights::standard(&t);
            lines.head + 2.0 * lines.row + 1.0
        } else {
            ui.available_height()
        };
        let editor = open_row.zip(open.as_mut()).map(|(row, open)| CellEditor {
            row,
            column: column_of(open.cell),
            text: &mut open.text,
            focus: std::mem::take(&mut open.focus),
        });
        let response = DataTable::new(TABLE_ID, &columns, places.len())
            .state(&mut table)
            .groups(&groups)
            .facts_by_columns()
            .band_words(&mut band_words)
            .standard_rows()
            .cell_selection()
            .multi_select()
            .max_height(height)
            .reveal_selection(reveal)
            .focus(turned)
            .editing(editor)
            .show(ui, |row| {
                point_cells(&bench, &shown, places[row], open_row == Some(row))
            });
        self.table = table;
        self.open = open;
        self.focused = response.focused;
        if empty {
            ui.add_space(t.metrics.row_h * 0.5);
            ui.horizontal(|ui| {
                ui.add_space(PANEL_INSET);
                let said = egui::RichText::new(NO_POINTS)
                    .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                    .color(t.color.text_dim);
                ui.add(egui::Label::new(said).wrap());
            });
        }
        if let Some((band, quantity)) = quantity {
            self.change(edit, |bench| bench.bands[band].quantity = quantity);
        }
        let said = left
            .and_then(|Left { well, text, onward }| self.finish_well(edit, well, &text, onward));
        self.answer(ui.ctx(), edit, &places, &response);
        if self.open.is_some() {
            keep_escape(ui);
        }
        if menu.is_some() {
            self.menu = menu;
        }
        said
    }

    /// What a band says of its curve: its mark as the plot draws it, and the
    /// biases that tell it from the others. Returns where the words end.
    #[allow(clippy::too_many_arguments)]
    fn band_words(
        &mut self,
        ui: &mut Ui,
        bench: &BenchSheet,
        shown: &[BandShown],
        at: usize,
        room: Rect,
        left: &mut Option<Left>,
        quantity: &mut Option<(usize, usize)>,
    ) -> f32 {
        let t = Tokens::get(ui.ctx());
        let band = &bench.bands[at];
        let plots = &bench.bench.plots;
        let read = shown.get(at);
        let ink = read
            .and_then(|read| read.slot)
            .map_or(t.color.text_dim, |slot| {
                t.color.traces[slot % t.color.traces.len()]
            });
        let swatch = Rect::from_center_size(
            pos2(room.left() + MARK_SIDE * 0.5, room.center().y),
            vec2(MARK_SIDE, MARK_SIDE),
        );
        // A curve with no points has none in the plot to be told by.
        let mark = read.and_then(|read| read.mark);
        let words = if let Some(mark) = mark {
            paint_marker_swatch(ui.painter(), swatch, ink, mark, egui::Color32::TRANSPARENT);
            swatch.right() + NAME_GAP
        } else {
            room.left()
        };
        let mut row = WellRow::new(ui, words, room.center().y);
        let mut end = None;
        if plots.curves.len() > 1 {
            let curves = plots.curves.iter();
            let names = curves
                .map(|curve| bench.bench.shown(*curve))
                .collect::<Vec<_>>();
            let label = format!("What curve {} plots", at + 1);
            if let Some(picked) = row_select(&mut row, &label, &names[band.quantity], &names) {
                *quantity = Some((at, picked));
            }
            end = Some(row.x);
        }
        let temperature = bench.bench.fixture.temperature_family();
        let wells = [
            plots.step.map(|step| (Well::Step(at), &band.step, step)),
            temperature.then_some((Well::Temperature(at), &band.temperature, TEMPERATURE)),
        ];
        for (well, stored, quantity) in wells.into_iter().flatten() {
            if end.is_some() {
                row.x += GROUP_GAP;
            }
            let name = bench.bench.shown(quantity);
            row.name(&name);
            if let Some(finished) = self.well(&mut row, well, stored, &name) {
                *left = Some(finished);
            }
            row.unit(quantity.unit);
            end = Some(row.x);
        }
        end.unwrap_or_else(|| {
            row.words(&bench.bench.shown(plots.curves[band.quantity]));
            row.x
        })
    }
}

/// How wide band `at`'s words stand, as [`DatasheetView::band_words`] sets
/// them with each well holding what is kept in it.
fn band_words_width(ui: &Ui, bench: &BenchSheet, shown: &[BandShown], at: usize) -> f32 {
    let band = &bench.bands[at];
    let plots = &bench.bench.plots;
    let marked = shown.get(at).and_then(|read| read.mark).is_some();
    let mut row = RowSpan::new(ui, if marked { MARK_SIDE + NAME_GAP } else { 0.0 });
    let mut end = None;
    if plots.curves.len() > 1 {
        let curves = plots.curves.iter();
        let names = curves
            .map(|curve| bench.bench.shown(*curve))
            .collect::<Vec<_>>();
        row.room(select_width(ui, &names));
        end = Some(row.x);
    }
    let temperature = bench.bench.fixture.temperature_family();
    let wells = [
        plots.step.map(|step| (&band.step, step)),
        temperature.then_some((&band.temperature, TEMPERATURE)),
    ];
    for (stored, quantity) in wells.into_iter().flatten() {
        if end.is_some() {
            row.x += GROUP_GAP;
        }
        row.name(&bench.bench.shown(quantity));
        row.well(stored);
        row.unit(quantity.unit);
        end = Some(row.x);
    }
    end.unwrap_or_else(|| {
        row.words(&bench.bench.shown(plots.curves[band.quantity]));
        row.x
    })
}

/// How wide the table stands with each column as wide as its values and
/// its head, and each band's head whole.
fn table_wanted(ui: &Ui, bench: &BenchSheet, shown: &[BandShown]) -> f32 {
    // Each row as it stands when not open for typing, but for the words of
    // a value refused, which run on over the cells after it and ask for no
    // room of their own.
    let rows = places(bench)
        .into_iter()
        .map(|place| point_cells(bench, shown, place, true))
        .collect::<Vec<_>>();
    let least = value_least(ui, &heads(&bench.bench));
    let columns = columns(ui, &bench.bench);
    let widths = columns.iter().enumerate().map(|(at, column)| {
        let cells = rows.iter().filter_map(|cells| cells.get(at));
        let least = if at == 0 { NUMBER_WIDTH } else { least };
        fitted_standard_width(ui, column.head(), cells).max(least)
    });
    let bands = (0..bench.bands.len()).map(|at| band_width(ui, bench, shown, at));
    let columns = widths.sum::<f32>() + scroll_room(ui);
    bands.fold(columns, f32::max)
}

/// How wide band `at`'s head stands whole: its fold mark, its words, its
/// count and its facts, then the table's edge and the room it keeps clear
/// of its scroll bar.
fn band_width(ui: &Ui, bench: &BenchSheet, shown: &[BandShown], at: usize) -> f32 {
    let width = |text: &str, font: egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font, egui::Color32::PLACEHOLDER)
            .size()
            .x
    };
    let read = shown.get(at);
    let count = match read.map_or(0, |read| read.read.rows.len()) {
        0 => 0.0,
        count => {
            width(
                &count.to_string(),
                theme::mono(tokens::FS_0, FontWeight::Regular),
            ) + CELL_PAD
        }
    };
    let facts = read.and_then(band_facts).map_or(0.0, |(said, _)| {
        width(said.text(), theme::sans(tokens::FS_0, FontWeight::Regular)) + 2.0 * CELL_PAD
    });
    let words = TABLE_EDGE_INSET + FOLD_MARK_SIDE + CELL_PAD * 0.5;
    words
        + band_words_width(ui, bench, shown, at)
        + count
        + facts
        + TABLE_EDGE_INSET
        + scroll_room(ui)
}

/// What the bar's `action` is called.
const fn action_label(action: BarAction) -> &'static str {
    match action {
        BarAction::AddCurve => ADD_CURVE,
        BarAction::OpenFile => OPEN_FILE,
    }
}

/// How wide the bar's `actions` stand side by side.
fn actions_width(ui: &Ui, actions: &[BarAction]) -> f32 {
    let widths = actions
        .iter()
        .map(|action| Button::new(action_label(*action)).measured_width(ui));
    widths.sum::<f32>() + PAGE_BAR_GAP * actions.len().saturating_sub(1) as f32
}

/// A select on a row of wells, as wide as its widest choice.
fn row_select(
    row: &mut WellRow<'_>,
    label: &str,
    selected: &str,
    options: &[String],
) -> Option<usize> {
    let room = row.room(select_width(row.ui, options));
    let id = Id::new((TABLE_ID, label));
    let mut control = row.ui.new_child(UiBuilder::new().id(id).max_rect(room));
    control.spacing_mut().interact_size.y = room.height();
    select(&mut control, label, label, selected, options, room.width())
}

/// The table's columns: the rows' numbers, then the two values of a point
/// and the two the model gives. Each is as wide as its widest value and no
/// narrower than the widest of the quantities' heads, so they stand at one
/// width, close enough to read a row across, until a longer value lands; the
/// width they leave stays empty after the last.
fn columns(ui: &Ui, bench: &Bench) -> Vec<Column> {
    let heads = heads(bench);
    let least = value_least(ui, &heads);
    let number = |head: &str| Column::name(head, least).align(Align::Right).unsortable();
    vec![
        Column::number("", NUMBER_WIDTH).unsortable(),
        number(&heads[0]),
        number(&heads[1]),
        number("Model").tooltip("What the model gives at the point."),
        number("Error").tooltip("How far the model is from the point, relative to it."),
    ]
}

/// The heads of the columns of a point's two values: the X axis's
/// quantity, then those the curves plot.
fn heads(bench: &Bench) -> [String; 2] {
    let units = unit_columns(bench);
    let curves = units[1..].iter().map(UnitColumn::head).collect::<Vec<_>>();
    [units[0].head(), curves.join(", ")]
}

/// The least a column of values stands at: as wide as the widest of the
/// values' `heads`, and never narrower than a value.
fn value_least(ui: &Ui, heads: &[String; 2]) -> f32 {
    heads
        .iter()
        .map(|head| fitted_standard_width(ui, head, []))
        .fold(VALUE_WIDTH, f32::max)
        .ceil()
}

/// What a band's head says at its end: why its points are not drawn, or
/// how far the model is from them.
fn band_facts(read: &BandShown) -> Option<(TextRun, Tone)> {
    if let Some(refusal) = &read.read.refusal {
        return Some((TextRun::Value(refusal.clone()), Tone::Error));
    }
    let said = |fit: f64| TextRun::Muted(format!("error {fit:.1} %"));
    read.fit.map(|fit| (said(fit), Tone::Neutral))
}

/// The bands: how many points each has, and at its end how far the model is
/// from them, or why they are not drawn.
fn groups(bench: &BenchSheet, shown: &[BandShown]) -> Vec<Group> {
    let mut names: Vec<String> = Vec::new();
    let mut first_row = 0;
    let mut groups = Vec::with_capacity(bench.bands.len());
    for (at, band) in bench.bands.iter().enumerate() {
        let name = bench.name(band);
        // A band folds by what it is called, so each is called its own.
        let alike = names.iter().filter(|held| **held == name).count();
        let label = if alike == 0 {
            name.clone()
        } else {
            format!("{name} ({})", alike + 1)
        };
        names.push(name);
        let points = shown.get(at).map_or(0, |read| read.read.rows.len());
        let mut group = Group::new(label, first_row);
        group = match points {
            0 => group.uncounted(),
            count => group.counting(count),
        };
        if let Some((said, tone)) = shown.get(at).and_then(band_facts) {
            group = group.facts(vec![said], tone);
        }
        groups.push(group);
        first_row += band.rows.len() + 1;
    }
    groups
}

/// One row's cells; the one `open` for typing says nothing of itself yet.
fn point_cells(bench: &BenchSheet, shown: &[BandShown], place: Place, open: bool) -> Vec<Cell> {
    let Place { band, row } = place;
    let held = &bench.bands[band];
    let mut cells = vec![Cell::faint((row + 1).to_string())];
    let Some(values) = held.rows.get(row) else {
        cells.extend([Cell::number("").editable(), Cell::number("").editable()]);
        cells.extend([Cell::empty(), Cell::empty()]);
        return cells;
    };
    let read = shown.get(band);
    let refused = read.and_then(|read| {
        let refused = &read.read.refused;
        let at = refused
            .binary_search_by_key(&row, |(row, _, _)| *row)
            .ok()?;
        refused.get(at)
    });
    cells.extend(values.iter().enumerate().map(|(cell, text)| {
        let value = Cell::number(text.clone()).editable();
        match refused {
            Some((_, at, _)) if *at == cell => value.toned(Tone::Error),
            _ => value.strong(),
        }
    }));
    if let Some((_, cell, why)) = refused.filter(|_| !open) {
        // A value still to come is said, and one that is none is marked.
        let said = Cell::text(why.clone()).over_next(1);
        cells.push(if values[*cell].is_empty() {
            said.dimmed()
        } else {
            said.toned(Tone::Error)
        });
        cells.push(Cell::empty());
        return cells;
    }
    let drawn = read.filter(|read| read.slot.is_some());
    let point = drawn.and_then(|read| {
        let point = read.read.rows.binary_search(&row).ok()?;
        Some((*read.model.get(point)?, *read.error.get(point)?))
    });
    let Some((model, error)) = point else {
        cells.extend([Cell::empty(), Cell::empty()]);
        return cells;
    };
    let unit = bench.bench.units[held.quantity];
    let scale = unit_scale(unit, bench.bench.plots.curves[held.quantity].unit).unwrap_or(1.0);
    cells.push(model.map_or_else(
        || Cell::absent().hint("The curve does not reach this point."),
        |model| Cell::number(short(model / scale)).dimmed(),
    ));
    cells.push(error.map_or_else(Cell::empty, |error| {
        Cell::number(signed_percent(error)).dimmed()
    }));
    cells
}

/// A column's quantities that are in one unit: the X axis alone, then those
/// the curves plot.
struct UnitColumn {
    names: String,
    is_x: bool,
    plain: &'static str,
    unit: &'static str,
}

impl UnitColumn {
    fn head(&self) -> String {
        if self.unit.is_empty() {
            self.names.clone()
        } else {
            format!("{} ({})", self.names, self.unit)
        }
    }
}

fn unit_columns(bench: &Bench) -> Vec<UnitColumn> {
    let mut columns = vec![UnitColumn {
        names: bench.shown(bench.plots.x),
        is_x: true,
        plain: bench.plots.x.unit,
        unit: bench.x_unit,
    }];
    for (quantity, unit) in bench.plots.curves.iter().zip(&bench.units) {
        let name = bench.shown(*quantity);
        let mut curves = columns[1..].iter_mut();
        match curves.find(|column| column.plain == quantity.unit) {
            Some(column) => {
                column.names.push_str(", ");
                column.names.push_str(&name);
            }
            None => columns.push(UnitColumn {
                names: name,
                is_x: false,
                plain: quantity.unit,
                unit,
            }),
        }
    }
    columns
}

/// `value` to four figures over the scale letter a reader types after a
/// value, the last figure a nought too, so the values of a column read alike
/// and as the typed ones beside them do: `2.979m` by `3.5m`.
fn short(value: f64) -> String {
    let rounded = format!("{value:.3e}").parse::<f64>().unwrap_or(value);
    if rounded == 0.0 || !rounded.is_finite() {
        return format!("{rounded}");
    }
    let (scale, letter) = strip::SCALES
        .iter()
        .copied()
        .find(|(scale, _)| rounded.abs() >= *scale)
        .unwrap_or((1.0e-15, "f"));
    let scaled = rounded / scale;
    // The decade the mantissa is in, past the error a rescale carries.
    let decade = (scaled.abs() * (1.0 + 1.0e-9)).log10().floor() as i32;
    let decimals = (3 - decade).clamp(0, 3) as usize;
    format!("{scaled:.decimals$}{letter}").replace('-', "\u{2212}")
}

/// A relative error in percent, its sign always shown.
fn signed_percent(error: f64) -> String {
    let percent = format!("{:.1} %", (error * 100.0).abs());
    if percent == "0.0 %" {
        percent
    } else if error < 0.0 {
        format!("\u{2212}{percent}")
    } else {
        format!("+{percent}")
    }
}

#[cfg(test)]
mod tests {
    use super::short;

    #[test]
    fn a_models_value_reads_to_four_figures_over_its_scale_letter() {
        let read = [
            (0.002979, "2.979m"),
            (0.00314, "3.140m"),
            (117.0, "117.0"),
            (99.02, "99.02"),
            (4.803e-6, "4.803u"),
            (-0.0021, "\u{2212}2.100m"),
            // A fourth figure that carries moves the decade, or the letter.
            (9.99995, "10.00"),
            (999.96, "1.000k"),
            (0.99996e-3, "1.000m"),
            (0.0, "0"),
        ];
        for (value, text) in read {
            assert_eq!(short(value), text, "{value}");
        }
    }
}
