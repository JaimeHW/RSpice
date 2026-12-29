//! A list of values typed one to a row, as a compact table: the table a card
//! holds where a line of comma-separated values would ask the reader to know
//! its syntax.
//!
//! A head names the quantity and its unit once ("Resistance (Ω)") over a
//! narrow column of row numbers. Each row stands at a standard table's row
//! height, ruled at its foot, its value right-aligned in mono as a table
//! sets figures, and reads as plain text: a press, Tab or an arrow key edits
//! it where it stands, so nothing moves, and the row being typed in shows a
//! quiet edge. A row's remove button shows at its right end while the
//! pointer is on the row or the keyboard is in it, so Tab from the value
//! reaches it; Delete or Backspace in an empty row takes the row away too.
//! The last row adds one. Enter in a row with a value opens an empty row
//! under it and moves there, so a long list is typed value, Enter, value;
//! Enter in an empty row is the list done, and is left for the card to take
//! as its own Enter. A paste of several values fills a row each. A value the
//! caller says does not read numbers its row in the error tone and says why
//! on hover. Past `rows_shown` rows the rows scroll under the head, and only
//! the rows in view are laid out. [`value_rows`] draws the same table read
//! only, for values the reader sees but does not type.

use egui::{
    Align, Align2, Id, Key, Modifiers, Rangef, Rect, Response, Sense, Stroke, Ui, pos2, vec2,
};

use crate::arranged::Noted as _;
use crate::icons::Icon;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

use super::table::{CELL_PAD, LineHeights};
use super::{IconButton, form};

/// How many rows a list shows before it scrolls.
const ROWS_SHOWN: usize = 8;
/// Side of a row's remove button.
pub(crate) const REMOVE_SIDE: f32 = 16.0;
/// Air between a row's value and its remove button.
const REMOVE_GAP: f32 = 4.0;
/// Air between a row's value and the quiet edge it shows while typed in.
const EDGE_AIR: f32 = 4.0;

/// One list of values, edited in place. Built, shown and discarded in a
/// frame: the values live in the caller's state.
pub struct ValueList<'a> {
    id: Id,
    label: &'a str,
    head: &'a str,
    add: &'a str,
    problems: &'a [Option<String>],
    rows_shown: usize,
}

/// What the reader did to a value list this frame.
#[derive(Debug, Clone, Default)]
pub struct ValueListResponse {
    /// A value was typed, or a row added or taken away.
    pub changed: bool,
    /// Enter in an empty row: every value is written. The Enter is left
    /// unread, for the card the list stands in.
    pub finished: bool,
    /// The value that holds the keyboard, if one does.
    pub focused: Option<Response>,
}

impl<'a> ValueList<'a> {
    /// A list whose values are each named `label` and their row's number to
    /// assistive technology ("R1 resistance 2"), under a head that reads
    /// `head` ("Resistance (Ω)"), and ending on a row that adds one and reads
    /// `add` ("+ Add value").
    pub fn new(id_salt: impl egui::AsId, label: &'a str, head: &'a str, add: &'a str) -> Self {
        Self {
            id: Id::new(id_salt),
            label,
            head,
            add,
            problems: &[],
            rows_shown: ROWS_SHOWN,
        }
    }

    /// Why each row's value does not read, by row; `None` for one that does.
    pub fn problems(mut self, problems: &'a [Option<String>]) -> Self {
        self.problems = problems;
        self
    }

    /// How many rows stand before the list scrolls.
    pub fn rows_shown(mut self, rows: usize) -> Self {
        self.rows_shown = rows.max(1);
        self
    }

    /// The id of the value in row `index`.
    fn value_id(&self, index: usize) -> Id {
        self.id.with(("value", index))
    }

    /// Show the list over `values`. `caret` names the row that takes the
    /// keyboard this frame, its words selected; the list clears it once that
    /// row has it, and sets it when Enter, an arrow key or the add row moves
    /// the caret.
    pub fn show(
        self,
        ui: &mut Ui,
        values: &mut Vec<String>,
        caret: &mut Option<usize>,
    ) -> ValueListResponse {
        if values.is_empty() {
            values.push(String::new());
        }
        let mut out = ValueListResponse::default();
        self.keys(ui, values, caret, &mut out);

        let t = Tokens::get(ui.ctx());
        let row_h = LineHeights::standard(&t).row;
        let columns = Columns::of(ui, values.len());
        head(ui, self.head, &columns);

        // The add row is the table's last.
        let rows = values.len() + 1;
        let view_h = row_h * rows.min(self.rows_shown) as f32;
        let offset_id = self.id.with("offset");
        // As tall as its rows up to the cap from the frame they change, not
        // only as tall as the card was a frame ago.
        let mut area = egui::ScrollArea::vertical()
            .id_salt(self.id.with("rows"))
            .min_scrolled_height(view_h)
            .max_height(view_h)
            .auto_shrink([false, true]);
        // The row taking the caret is brought into view, as little scrolled
        // as that takes, and given the caret once it is laid out.
        let taking = caret.take().map(|index| index.min(values.len() - 1));
        if let Some(index) = taking {
            let held = ui.data(|data| data.get_temp::<f32>(offset_id).unwrap_or(0.0));
            let top = row_h * index as f32;
            let offset = held.clamp(top + row_h - view_h, top).max(0.0);
            area = area.vertical_scroll_offset(offset);
        }

        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        let mut took = false;
        let mut entered = None;
        let mut remove = None;
        let mut add = false;
        let scrolled = area.show_rows(ui, row_h, rows, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for index in range {
                if index == values.len() {
                    add = self.add_row(ui, row_h);
                    continue;
                }
                let (row, _) = ruled_row(ui, row_h, Sense::hover());
                let problem = self.problems.get(index).and_then(Option::as_deref);
                number(ui, &columns, row, index, problem.is_some());
                let id = self.value_id(index);
                let field = columns.field(row);
                if ui.memory(|memory| memory.has_focus(id)) {
                    ui.painter().rect_stroke(
                        field,
                        t.radius,
                        Stroke::new(1.0, t.color.border_strong),
                        egui::StrokeKind::Inside,
                    );
                }
                let edit = egui::TextEdit::singleline(&mut values[index])
                    .id(id)
                    .frame(
                        egui::Frame::new().inner_margin(egui::Margin::symmetric(EDGE_AIR as i8, 0)),
                    )
                    .font(value_font())
                    .text_color(t.color.text)
                    .horizontal_align(Align::Max)
                    .vertical_align(Align::Center)
                    .desired_width(f32::INFINITY)
                    .min_size(field.size());
                // In a child of its own: `Ui::put` would move the row
                // cursor up to the field's foot, and the next row with it.
                let mut cell = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt((self.id, "cell", index))
                        .max_rect(field)
                        .layout(egui::Layout::centered_and_justified(
                            egui::Direction::TopDown,
                        )),
                );
                let mut response = cell.add(edit);
                form::name_control(ui, &response, &format!("{} {}", self.label, index + 1));
                if taking == Some(index) {
                    take_caret(ui, &response, &values[index]);
                    took = true;
                }
                out.changed |= response.changed();
                if let Some(problem) = problem {
                    let problem = problem.to_owned();
                    ui.ctx().accesskit_node_builder(response.id, |node| {
                        node.set_description(problem.clone());
                        node.set_invalid(egui::accesskit::Invalid::True);
                    });
                    response = response.on_hover_text(problem);
                }
                if response.has_focus() {
                    out.focused = Some(response.clone());
                }
                if response.lost_focus() && enter {
                    entered = Some(index);
                }
                if self.remove_button(ui, row, &columns, index, &response, &values[index]) {
                    remove = Some(index);
                }
            }
        });
        let scrolled = scrolled.noted(ui.ctx());
        ui.data_mut(|data| data.insert_temp(offset_id, scrolled.state.offset.y));
        // A row the rows in view did not reach yet, as they grow to show it,
        // takes the caret on a later frame.
        if !took {
            *caret = taking;
        }

        if let Some(index) = entered {
            if values[index].trim().is_empty() {
                out.finished = true;
            } else {
                values.insert(index + 1, String::new());
                *caret = Some(index + 1);
                out.changed = true;
                consume_enter(ui);
            }
        }
        if let Some(index) = remove {
            values.remove(index);
            if values.is_empty() {
                values.push(String::new());
            }
            *caret = Some(index.min(values.len() - 1));
            out.changed = true;
            consume_enter(ui);
        }
        if add {
            values.push(String::new());
            *caret = Some(values.len() - 1);
            out.changed = true;
            consume_enter(ui);
        }
        out
    }

    /// The keys the list takes from the row that holds the keyboard before
    /// its value reads them: Up and Down to the row over or under it, Delete
    /// or Backspace in an empty row to take it away, and a paste of several
    /// values to fill a row each.
    fn keys(
        &self,
        ui: &mut Ui,
        values: &mut Vec<String>,
        caret: &mut Option<usize>,
        out: &mut ValueListResponse,
    ) {
        let Some(focused) = ui.memory(|memory| memory.focused()) else {
            return;
        };
        let Some(index) = (0..values.len()).find(|index| self.value_id(*index) == focused) else {
            return;
        };
        let (up, down) = ui.input_mut(|input| {
            (
                input.consume_key(Modifiers::NONE, Key::ArrowUp),
                input.consume_key(Modifiers::NONE, Key::ArrowDown),
            )
        });
        if up && index > 0 {
            *caret = Some(index - 1);
        } else if down && index + 1 < values.len() {
            *caret = Some(index + 1);
        }
        if values[index].is_empty() && values.len() > 1 {
            let (back, delete) = ui.input_mut(|input| {
                (
                    input.consume_key(Modifiers::NONE, Key::Backspace),
                    input.consume_key(Modifiers::NONE, Key::Delete),
                )
            });
            if back || delete {
                values.remove(index);
                let next = if back { index.saturating_sub(1) } else { index };
                *caret = Some(next.min(values.len() - 1));
                out.changed = true;
                return;
            }
        }
        let pasted = ui.input_mut(|input| {
            let at = input.events.iter().position(
                |event| matches!(event, egui::Event::Paste(text) if pasted_values(text).len() > 1),
            )?;
            match input.events.remove(at) {
                egui::Event::Paste(text) => Some(pasted_values(&text)),
                _ => None,
            }
        });
        if let Some(pasted) = pasted {
            // Over a row that is empty or wholly selected, the paste starts
            // in it; otherwise it follows it.
            let over = values[index].is_empty() || wholly_selected(ui, focused, &values[index]);
            let first = if over { index } else { index + 1 };
            let count = pasted.len();
            if over {
                values.remove(index);
            }
            for (offset, value) in pasted.into_iter().enumerate() {
                values.insert(first + offset, value);
            }
            *caret = Some(first + count - 1);
            out.changed = true;
        }
    }

    /// The row that adds a row: subdued words, not a button's frame.
    /// Returns whether it was pressed.
    fn add_row(&self, ui: &mut Ui, row_h: f32) -> bool {
        let t = Tokens::get(ui.ctx());
        let (row, response) = ruled_row(ui, row_h, Sense::click());
        let lit = response.hovered() || response.has_focus();
        if lit {
            let fill = Rect::from_min_max(row.min, pos2(row.right(), row.bottom() - 1.0));
            ui.painter().rect_filled(fill, 0.0, t.color.bg_hover);
        }
        ui.painter().text(
            pos2(row.left() + CELL_PAD, middle(row)),
            Align2::LEFT_CENTER,
            self.add,
            theme::sans(tokens::FS_1, FontWeight::Regular),
            if lit {
                t.color.text_dim
            } else {
                t.color.text_faint
            },
        );
        let add = self.add;
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, add));
        response.clicked()
    }

    /// The remove button at `row`'s right end, standing while the row is
    /// pointed at or the keyboard is in it: in its value, or on the button
    /// itself, which Tab from the value reaches. Returns whether it was
    /// pressed.
    fn remove_button(
        &self,
        ui: &mut Ui,
        row: Rect,
        columns: &Columns,
        index: usize,
        value: &Response,
        words: &str,
    ) -> bool {
        let mut slot = ui.new_child(
            egui::UiBuilder::new()
                .id_salt((self.id, "remove", index))
                .max_rect(columns.remove(row))
                .layout(egui::Layout::left_to_right(Align::Center)),
        );
        let button_id = slot.next_auto_id();
        let keyboard_on_button = ui.ctx().memory(|memory| memory.focused()) == Some(button_id);
        if !(ui.rect_contains_pointer(row) || value.has_focus() || keyboard_on_button) {
            return false;
        }
        let tooltip = format!("Remove {}", words.trim());
        IconButton::new(Icon::Close)
            .size(REMOVE_SIDE, REMOVE_SIDE)
            .tooltip(&tooltip)
            .show(&mut slot)
            .clicked()
    }
}

/// `count` values, each a row of the same table as [`ValueList`] draws but
/// read only, under a head that reads `head_words`: its number, and the
/// words `value` gives for it right-aligned in mono where a typed value
/// stands, named with `unit` to assistive technology. Past `rows_shown` rows
/// they scroll under the head, and only the rows in view are laid out, or
/// their words asked for.
pub fn value_rows(
    ui: &mut Ui,
    id_salt: impl egui::AsId,
    head_words: &str,
    unit: &str,
    count: usize,
    rows_shown: usize,
    value: impl Fn(usize) -> String,
) {
    if count == 0 {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let row_h = LineHeights::standard(&t).row;
    let columns = Columns::of(ui, count);
    head(ui, head_words, &columns);
    let view_h = row_h * count.min(rows_shown.max(1)) as f32;
    egui::ScrollArea::vertical()
        .id_salt(Id::new(id_salt).with("rows"))
        .min_scrolled_height(view_h)
        .max_height(view_h)
        .auto_shrink([false, true])
        .show_rows(ui, row_h, count, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for index in range {
                let value = value(index);
                let (row, response) = ruled_row(ui, row_h, Sense::hover());
                let words = format!("{value} {unit}");
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Label, true, words.trim())
                });
                number(ui, &columns, row, index, false);
                ui.painter().text(
                    pos2(columns.field.max - EDGE_AIR, middle(row)),
                    Align2::RIGHT_CENTER,
                    &value,
                    value_font(),
                    t.color.text,
                );
            }
        })
        .noted(ui.ctx());
}

/// Where a list's columns stand across the width it is shown in.
struct Columns {
    /// Where the row numbers end, right-aligned.
    number_right: f32,
    /// Where a value's field stands, its words inset by [`EDGE_AIR`].
    field: Rangef,
    /// Where a row's remove button stands.
    remove: Rangef,
}

impl Columns {
    /// The columns for `count` rows in `ui`'s width: numbers as wide as the
    /// widest, the remove button at the right end, the value between.
    fn of(ui: &Ui, count: usize) -> Self {
        let t = Tokens::get(ui.ctx());
        let left = ui.cursor().left();
        let right = left + ui.available_width();
        let digits = "0".repeat(count.max(1).to_string().len());
        let figures = ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(digits, number_font(), t.color.text_faint)
                .size()
                .x
        });
        let number_right = left + CELL_PAD + figures;
        let remove = Rangef::new(right - CELL_PAD - REMOVE_SIDE, right - CELL_PAD);
        let field = Rangef::new(number_right + CELL_PAD, remove.min - REMOVE_GAP + EDGE_AIR);
        Self {
            number_right,
            field,
            remove,
        }
    }

    /// A value's field in `row`: the value column, a little shorter than
    /// the row, clear of the rule at its foot.
    fn field(&self, row: Rect) -> Rect {
        Rect::from_x_y_ranges(self.field, row.top() + 3.0..=row.bottom() - 4.0)
    }

    /// The remove button's square in `row`, centred over its rule.
    fn remove(&self, row: Rect) -> Rect {
        Rect::from_center_size(
            pos2(self.remove.center(), middle(row)),
            vec2(REMOVE_SIDE, REMOVE_SIDE),
        )
    }
}

/// The head over a list: `words` over the values, right-aligned as they
/// are, and `#` over the row numbers, on a table head's band.
fn head(ui: &mut Ui, words: &str, columns: &Columns) {
    let t = Tokens::get(ui.ctx());
    let height = LineHeights::standard(&t).head;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, crate::panels::section_band_fill(&t));
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    let font = theme::sans(tokens::FS_0, FontWeight::Medium);
    painter.text(
        pos2(columns.number_right, rect.center().y),
        Align2::RIGHT_CENTER,
        "#",
        font.clone(),
        t.color.text_dim,
    );
    let end = columns.field.max - EDGE_AIR;
    let room = (end - columns.field.min).max(1.0);
    let galley = ui.fonts_mut(|fonts| {
        fonts.layout_job(egui::text::LayoutJob {
            wrap: egui::text::TextWrapping::truncate_at_width(room),
            ..egui::text::LayoutJob::simple_singleline(words.to_owned(), font, t.color.text_dim)
        })
    });
    let at = pos2(
        end - galley.size().x,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(at, galley, t.color.text_dim);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, words));
}

/// Row `index`'s number, right-aligned in its column, in the error tone
/// when its value does not read.
fn number(ui: &Ui, columns: &Columns, row: Rect, index: usize, refused: bool) {
    let t = Tokens::get(ui.ctx());
    ui.painter().text(
        pos2(columns.number_right, middle(row)),
        Align2::RIGHT_CENTER,
        (index + 1).to_string(),
        number_font(),
        if refused {
            t.color.err
        } else {
            t.color.text_faint
        },
    );
}

/// The face of a row's value: a standard table's figures.
fn value_font() -> egui::FontId {
    theme::mono(tokens::FS_1, FontWeight::Regular)
}

/// The face of a row's number.
fn number_font() -> egui::FontId {
    theme::mono(tokens::FS_0, FontWeight::Regular)
}

/// The middle of `row` over the rule at its foot.
fn middle(row: Rect) -> f32 {
    row.top() + (row.height() - 1.0) * 0.5
}

/// One row `row_h` tall across the whole width, ruled at its foot.
fn ruled_row(ui: &mut Ui, row_h: f32, sense: Sense) -> (Rect, Response) {
    let t = Tokens::get(ui.ctx());
    let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), sense);
    ui.painter().hline(
        row.x_range(),
        row.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    (row, response)
}

/// The values a paste of `text` writes, a row each: its entries split at
/// commas, semicolons, tabs, line ends and spaces, a unit written after a
/// space kept with its number ("1.8 V, 2 V" is two values).
fn pasted_values(text: &str) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    for entry in text.split([',', ';', '\t', '\n', '\r']) {
        let mut joinable = false;
        for word in entry.split_whitespace() {
            let starts_number = word
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_digit() || matches!(first, '+' | '-' | '.'));
            match values.last_mut() {
                Some(last) if joinable && !starts_number => {
                    last.push(' ');
                    last.push_str(word);
                    joinable = false;
                }
                _ => {
                    values.push(word.to_owned());
                    joinable = word.ends_with(|last: char| last.is_ascii_digit());
                }
            }
        }
    }
    values
}

/// Whether all of `text`, the words of the value `id`, is selected.
fn wholly_selected(ui: &Ui, id: Id, text: &str) -> bool {
    egui::TextEdit::load_state(ui.ctx(), id)
        .and_then(|state| state.cursor.char_range())
        .is_some_and(|range| {
            let [start, end] = range.sorted_cursors();
            let whole = egui::text::CharIndex(text.chars().count());
            start.index == egui::text::CharIndex(0) && end.index == whole
        })
}

/// Give the keyboard to `response`'s value, its words selected so the first
/// key typed replaces them.
fn take_caret(ui: &Ui, response: &Response, value: &str) {
    response.request_focus();
    let id = response.id;
    let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(value.chars().count()),
        )));
    egui::TextEdit::store_state(ui.ctx(), id, state);
}

/// Take this frame's Enter and Space, which moved the caret or pressed a
/// row's button, from the card the list stands in.
fn consume_enter(ui: &Ui) {
    ui.input_mut(|input| {
        input.consume_key(Modifiers::NONE, Key::Enter);
        input.consume_key(Modifiers::NONE, Key::Space);
    });
}

#[cfg(test)]
mod tests;
