//! A short list of values typed one to a row: the table a card holds where a
//! line of comma-separated values would ask the reader to know its syntax.
//!
//! Each row is a table's row, ruled at its foot, holding one compact mono
//! well with the values' unit inside its trailing edge, as the inspector sets
//! a value's. A row's remove button shows while the pointer is on the row or
//! the keyboard is in it, so Tab from the well reaches it. An add row ends the
//! list. Enter in a row moves to the next one and, in the last row, adds a row
//! after it; Enter in an empty last row is the list done, and is left for the
//! card to take as its own Enter. A value the caller says does not read is
//! outlined in the error tone in its own row and says why on hover. Past
//! `rows_shown` rows the list scrolls. [`value_rows`] draws rows read only,
//! for values the reader sees but does not type, their words and unit where
//! a field's stand, so under a card's fields they read as a column of them.

use egui::{Align, Id, Key, Layout, Modifiers, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

use crate::icons::Icon;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

use super::table::{LineHeights, TABLE_EDGE_INSET};
use super::{Button, IconButton, compact_height, compact_mono_input_with_unit};

/// Air between a row's well and its remove button.
const BUTTON_GAP: f32 = 4.0;
/// Inset between a read-only row's trailing edge and its unit, as a well's.
const UNIT_INSET: f32 = 8.0;

/// One list of values, edited in place. Built, shown and discarded in a
/// frame: the values live in the caller's state.
pub struct ValueList<'a> {
    id: Id,
    label: &'a str,
    unit: &'a str,
    add: &'a str,
    problems: &'a [Option<String>],
    rows_shown: usize,
}

/// What the reader did to a value list this frame.
#[derive(Debug, Clone, Default)]
pub struct ValueListResponse {
    /// A value was typed, or a row added or taken away.
    pub changed: bool,
    /// Enter in the empty last row: every value is written. The Enter is
    /// left unread, for the card the list stands in.
    pub finished: bool,
    /// The well that holds the keyboard, if one does.
    pub focused: Option<Response>,
}

impl<'a> ValueList<'a> {
    /// A list whose wells are each named `label` and their row's number to
    /// assistive technology ("R1 resistance 2"), holding values in `unit`,
    /// and ending on an add row that reads `add` ("+ Add value").
    pub fn new(id_salt: impl egui::AsId, label: &'a str, unit: &'a str, add: &'a str) -> Self {
        Self {
            id: Id::new(id_salt),
            label,
            unit,
            add,
            problems: &[],
            rows_shown: 8,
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

    /// Show the list over `values`. `caret` names the row that takes the
    /// keyboard this frame, its words selected; the list clears it once that
    /// row has it, and sets it when Enter or the add row moves the caret.
    pub fn show(
        self,
        ui: &mut Ui,
        values: &mut Vec<String>,
        caret: &mut Option<usize>,
    ) -> ValueListResponse {
        if values.is_empty() {
            values.push(String::new());
        }
        let t = Tokens::get(ui.ctx());
        let row_h = LineHeights::standard(&t).row;
        let control = compact_height(&t.metrics);
        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        let mut out = ValueListResponse::default();
        let mut remove = None;
        let mut add = false;

        rule_over(ui);
        let shown = values.len().min(self.rows_shown);
        egui::ScrollArea::vertical()
            .id_salt(self.id.with("rows"))
            .max_height(row_h * shown as f32)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for index in 0..values.len() {
                    let (row, _, field, button) = row_rects(ui, row_h, control);
                    let mut well = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt((self.id, "value", index))
                            .max_rect(field)
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    let name = format!("{} {}", self.label, index + 1);
                    let mut response = compact_mono_input_with_unit(
                        &mut well,
                        &name,
                        &mut values[index],
                        field.width(),
                        self.unit,
                    );
                    out.changed |= response.changed();
                    if *caret == Some(index) {
                        take_caret(ui, &response, &values[index]);
                        *caret = None;
                    }
                    if let Some(Some(problem)) = self.problems.get(index) {
                        ui.painter().rect_stroke(
                            response.rect,
                            t.radius,
                            Stroke::new(1.0, t.color.err),
                            egui::StrokeKind::Inside,
                        );
                        let problem = problem.clone();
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
                        if index + 1 < values.len() {
                            *caret = Some(index + 1);
                            consume_enter(ui);
                        } else if values[index].trim().is_empty() {
                            out.finished = true;
                        } else {
                            add = true;
                            consume_enter(ui);
                        }
                    }

                    // The remove button stands while the row is pointed at
                    // or the keyboard is in it: in the well, or on the
                    // button itself, which Tab from the well reaches.
                    let mut slot = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt((self.id, "remove", index))
                            .max_rect(button)
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    let button_id = slot.next_auto_id();
                    let keyboard_on_button =
                        ui.ctx().memory(|memory| memory.focused()) == Some(button_id);
                    if ui.rect_contains_pointer(row) || response.has_focus() || keyboard_on_button {
                        let tooltip = format!("Remove {}", values[index].trim());
                        let pressed = IconButton::new(Icon::Close)
                            .size(button.width(), button.height())
                            .tooltip(&tooltip)
                            .show(&mut slot)
                            .clicked();
                        if pressed {
                            remove = Some(index);
                            consume_enter(ui);
                        }
                    }
                }
            });

        if let Some(index) = remove {
            values.remove(index);
            if values.is_empty() {
                values.push(String::new());
            }
            *caret = Some(index.min(values.len() - 1));
            out.changed = true;
        }
        let pressed = Button::new(self.add)
            .ghost()
            .min_width(ui.available_width())
            .show(ui)
            .clicked();
        if pressed {
            consume_enter(ui);
        }
        if add || pressed {
            values.push(String::new());
            *caret = Some(values.len() - 1);
            out.changed = true;
        }
        out
    }
}

/// `count` values, each a ruled row as [`ValueList`] draws it but read only,
/// across the whole width: the words `value` gives for it in mono where a
/// field's as wide stand, and its unit where the field's does, so under a
/// card's fields, in their column, the rows line up with them. Past
/// `rows_shown` rows they scroll, and only the rows in view are laid out, or
/// their words asked for.
pub fn value_rows(
    ui: &mut Ui,
    id_salt: impl egui::AsId,
    count: usize,
    unit: &str,
    rows_shown: usize,
    value: impl Fn(usize) -> String,
) {
    if count == 0 {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let row_h = LineHeights::standard(&t).row;
    let value_font = theme::field_mono();
    let unit_font = theme::sans(value_font.size, FontWeight::Regular);
    rule_over(ui);
    egui::ScrollArea::vertical()
        .id_salt(Id::new(id_salt).with("rows"))
        .max_height(row_h * count.min(rows_shown.max(1)) as f32)
        .auto_shrink([false, true])
        .show_rows(ui, row_h, count, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for index in range {
                let value = value(index);
                let (row, response) = ruled_row(ui, row_h);
                let words = format!("{value} {unit}");
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Label, true, words.trim())
                });
                // Centred over the rule at the row's foot, as a well is.
                let middle = row.top() + (row.height() - 1.0) * 0.5;
                let painter = ui.painter();
                painter.text(
                    pos2(row.left() + tokens::FIELD_TEXT_INSET, middle),
                    egui::Align2::LEFT_CENTER,
                    &value,
                    value_font.clone(),
                    t.color.text,
                );
                painter.text(
                    pos2(row.right() - UNIT_INSET, middle),
                    egui::Align2::RIGHT_CENTER,
                    unit,
                    unit_font.clone(),
                    t.color.text_faint,
                );
            }
        });
}

/// One row `row_h` tall across the whole width, ruled at its foot.
fn ruled_row(ui: &mut Ui, row_h: f32) -> (Rect, Response) {
    let t = Tokens::get(ui.ctx());
    let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
    ui.painter().hline(
        row.x_range(),
        row.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    (row, response)
}

/// One [`ruled_row`], and where its well and its remove button go: a
/// compact control's height with equal air over and under it, the button
/// at the trailing edge.
fn row_rects(ui: &mut Ui, row_h: f32, control: f32) -> (Rect, Response, Rect, Rect) {
    let (row, response) = ruled_row(ui, row_h);
    let top = row.top() + ((row.height() - 1.0 - control) * 0.5).max(0.0);
    let button = Rect::from_min_size(
        pos2(row.right() - TABLE_EDGE_INSET - control, top),
        vec2(control, control),
    );
    let field = Rect::from_min_max(
        pos2(row.left() + TABLE_EDGE_INSET, top),
        pos2(button.left() - BUTTON_GAP, top + control),
    );
    (row, response, field, button)
}

/// The rule over a list's first row, so its rows read as a table's.
fn rule_over(ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    let (rule, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(
        rule.x_range(),
        rule.center().y,
        Stroke::new(1.0, t.color.border),
    );
}

/// Give the keyboard to `response`'s well, its words selected so the first
/// key typed replaces them, and bring its row into view.
fn take_caret(ui: &Ui, response: &Response, value: &str) {
    response.request_focus();
    response.scroll_to_me(None);
    let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(value.chars().count()),
        )));
    egui::TextEdit::store_state(ui.ctx(), response.id, state);
}

/// Take this frame's Enter and Space, which moved the caret or pressed a
/// row's button, from the card the list stands in.
fn consume_enter(ui: &Ui) {
    ui.input_mut(|input| {
        input.consume_key(Modifiers::NONE, Key::Enter);
        input.consume_key(Modifiers::NONE, Key::Space);
    });
}
