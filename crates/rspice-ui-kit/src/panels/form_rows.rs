//! The rows a property form is made of beyond the typed field: the title
//! band that names what the form is for and holds its actions, the fold a
//! group of rows opens and closes under, a yes/no value as the kit's switch,
//! a link-like value that selects what it names, a value with the buttons
//! that change it, and the line that says why a field's value is refused.
//!
//! Every one of them stands on the same label and value columns as
//! [`super::property_row`], so a form read down its length has one label
//! edge and one field edge, whatever kind of row each line is.

use egui::{Align2, Id, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};

use super::body::{panel_bleed, panel_inset, property_row_height, section_block_gap};
use super::{elide_text, field_slot, row_label, row_slot};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};
use crate::widgets::{
    Button, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, paint_problem_mark,
};

/// Space above and below a title band's buttons.
const TITLE_BAND_GAP: f32 = 4.0;
/// Space between two of a title band's buttons.
const TITLE_ACTION_GAP: f32 = 6.0;
/// Space between a title's name, its kind and its occurrence.
const TITLE_GAP: f32 = 8.0;

/// An inspector's title band: what it inspects, named on one line — its name,
/// then what it is, then where it sits — with the object's actions at the
/// trailing edge as the kit's bordered buttons, in reading order, and a rule
/// closing the band. The name gives up room to the buttons, never the other
/// way round, and is cut at its end. Returns each button's response, in the
/// order given.
pub fn inspector_title(
    ui: &mut Ui,
    name: &str,
    kind: Option<&str>,
    occurrence: Option<&str>,
    buttons: Vec<Button<'_>>,
) -> Vec<Response> {
    let t = Tokens::get(ui.ctx());
    let inset = panel_inset(ui);
    let height = t.metrics.ctl_h + 2.0 * TITLE_BAND_GAP;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let spoken = [Some(name), kind, occurrence]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_label(spoken.as_str());
        node.set_level(3);
    });
    let band = Rect::from_x_y_ranges(
        (rect.left() + inset)..=(rect.right() - inset).max(rect.left() + inset),
        rect.y_range(),
    );
    let buttons_left = trailing_width(ui, &buttons, TITLE_ACTION_GAP)
        .map_or(band.right(), |width| {
            (band.right() - width).max(band.left())
        });
    let title_right = if buttons.is_empty() {
        band.right()
    } else {
        buttons_left - 2.0 * TITLE_ACTION_GAP
    };
    ui.painter().hline(
        panel_bleed(ui, rect).x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    if ui.is_rect_visible(rect) {
        let mut job = egui::text::LayoutJob::default();
        job.append(
            name,
            0.0,
            egui::TextFormat::simple(
                theme::sans(tokens::FS_2, FontWeight::SemiBold),
                t.color.text,
            ),
        );
        if let Some(kind) = kind {
            job.append(
                kind,
                TITLE_GAP,
                egui::TextFormat::simple(
                    theme::sans(tokens::FS_1, FontWeight::Regular),
                    t.color.text_dim,
                ),
            );
        }
        if let Some(occurrence) = occurrence {
            job.append(
                occurrence,
                TITLE_GAP,
                egui::TextFormat::simple(
                    theme::mono(tokens::FS_0, FontWeight::Regular),
                    t.color.text_faint,
                ),
            );
        }
        job.wrap =
            egui::text::TextWrapping::truncate_at_width((title_right - band.left()).max(1.0));
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        ui.painter().galley(
            Pos2::new(band.left(), rect.center().y - galley.size().y * 0.5),
            galley,
            t.color.text,
        );
    }
    let responses = show_trailing(
        ui,
        Rect::from_x_y_ranges(buttons_left..=band.right(), band.y_range()),
        buttons,
        TITLE_ACTION_GAP,
        t.metrics.ctl_h,
    );
    // The band rules its own bottom edge: a section header right under it
    // sits on that rule, not a gap below it with a second rule of its own.
    super::body::end_flush_band(ui);
    responses
}

/// The width `buttons` take side by side, `gap` apart; none for no buttons.
fn trailing_width(ui: &Ui, buttons: &[Button<'_>], gap: f32) -> Option<f32> {
    if buttons.is_empty() {
        return None;
    }
    let widths = buttons
        .iter()
        .map(|button| button.measured_width(ui))
        .sum::<f32>();
    Some(widths + gap * (buttons.len() - 1) as f32)
}

/// Show `buttons` left to right in `area`, `gap` apart and `height` tall,
/// centred in it, in a child that moves nothing: the row they stand in is
/// already allocated.
fn show_trailing(
    ui: &mut Ui,
    area: Rect,
    buttons: Vec<Button<'_>>,
    gap: f32,
    height: f32,
) -> Vec<Response> {
    if buttons.is_empty() {
        return Vec::new();
    }
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(area)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row.spacing_mut().item_spacing.x = gap;
    row.spacing_mut().interact_size.y = height;
    buttons
        .into_iter()
        .map(|button| button.show(&mut row))
        .collect()
}

/// The button that opens a title band's menu of further actions.
#[must_use]
pub fn title_menu_button<'a>() -> Button<'a> {
    Button::new("More").menu()
}

/// The menu `button` opens: `rows`, each enabled or not. Returns the index
/// of the row taken.
pub fn title_menu(button: &Response, rows: &[(&str, bool)]) -> Option<usize> {
    let mut taken = None;
    crate::widgets::menu_popup(button).show(|ui| {
        for (index, (label, enabled)) in rows.iter().enumerate() {
            if ui
                .add_enabled(*enabled, egui::Button::new(*label))
                .clicked()
            {
                taken = Some(index);
                ui.close();
            }
        }
    });
    taken
}

/// Side of the fold mark before a group's title, and the gap after it.
const FOLD_MARK_SIDE: f32 = 12.0;
const FOLD_MARK_GAP: f32 = 4.0;

/// Whether the fold `id` is open: what the reader last chose, kept with the
/// window's other remembered state, else `default_open`.
#[must_use]
pub fn fold_is_open(ui: &Ui, id: Id, default_open: bool) -> bool {
    ui.data_mut(|data| data.get_persisted::<bool>(id))
        .unwrap_or(default_open)
}

/// Remember the reader's choice for the fold `id`.
pub fn remember_fold(ui: &Ui, id: Id, open: bool) {
    ui.data_mut(|data| data.insert_persisted(id, open));
}

/// A group of a form's rows that opens and closes: its title after a fold
/// mark, on the label column, and `meta` muted at the trailing edge, which is
/// what a closed group says it holds. A press anywhere on the row, or Space
/// or Enter on it, asks for the other state; the caller keeps the state and
/// reads the press off the returned response.
///
/// It is the second header level, under a section's band: one section gap
/// above it unless it is the first thing under the band, and no band of its
/// own.
pub fn group_fold(ui: &mut Ui, title: &str, meta: Option<&str>, open: bool) -> Response {
    let t = Tokens::get(ui.ctx());
    section_block_gap(ui);
    let inset = panel_inset(ui);
    let height = property_row_height(ui);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(1.0), height),
        Sense::click(),
    );
    let spoken = meta.map_or_else(|| title.to_owned(), |meta| format!("{title}, {meta}"));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::CollapsingHeader,
            ui.is_enabled(),
            spoken.clone(),
        )
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_label(spoken.clone());
        node.set_level(4);
        node.set_expanded(open);
    });
    if ui.is_rect_visible(rect) {
        if response.hovered() {
            ui.painter()
                .rect_filled(panel_bleed(ui, rect), 0.0, t.color.bg_hover);
        }
        let left = rect.left() + inset;
        let right = rect.right() - inset;
        let mark = Rect::from_center_size(
            Pos2::new(left + FOLD_MARK_SIDE * 0.5, rect.center().y),
            Vec2::splat(FOLD_MARK_SIDE),
        );
        let icon = if open {
            crate::icons::Icon::ChevronDown
        } else {
            crate::icons::Icon::ChevronRight
        };
        icon.paint(ui.painter(), mark, t.color.text_faint);
        let meta_font = theme::mono(tokens::FS_0, FontWeight::Regular);
        let meta_galley = meta.map(|meta| {
            ui.painter()
                .layout_no_wrap(meta.to_owned(), meta_font.clone(), t.color.text_faint)
        });
        let meta_width = meta_galley.as_ref().map_or(0.0, |galley| galley.size().x);
        let title_left = left + FOLD_MARK_SIDE + FOLD_MARK_GAP;
        let title_font = theme::sans(tokens::FS_0, FontWeight::SemiBold);
        let room = (right - meta_width - 8.0 - title_left).max(0.0);
        let shown = elide_text(ui, title, &title_font, room);
        ui.painter().text(
            Pos2::new(title_left, rect.center().y),
            Align2::LEFT_CENTER,
            shown,
            title_font,
            t.color.text_dim,
        );
        if let Some(galley) = meta_galley {
            ui.painter().galley(
                Pos2::new(right - meta_width, rect.center().y - galley.size().y * 0.5),
                galley,
                t.color.text_faint,
            );
        }
        theme::paint_focus_ring(ui, &response, panel_bleed(ui, rect));
    }
    if response.has_focus()
        && ui.input_mut(|input| {
            input.consume_key(egui::Modifiers::NONE, egui::Key::Space)
                || input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
        })
    {
        let mut response = response;
        response.mark_changed();
        return response;
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Whether a fold row was asked to change this frame: pressed, or toggled from
/// the keyboard.
#[must_use]
pub fn fold_pressed(response: &Response) -> bool {
    response.clicked() || response.changed()
}

/// A yes/no value on a property row: the label in the label column and the
/// kit's switch at the start of the value column, which a press flips.
/// Returns the switch's response; it has `changed()` when it was flipped, and
/// the new value is then `!on`.
pub fn property_row_switch(ui: &mut Ui, label: &str, on: bool, enabled: bool) -> Response {
    let (slot, _) = field_slot(ui, None, Sense::hover());
    row_label(ui, slot.label, label);
    let field = slot.field();
    let target = Rect::from_min_size(
        field.min,
        Vec2::new(
            crate::widgets::SWITCH_WIDTH.min(field.width()),
            field.height(),
        ),
    );
    let mut response = ui.interact(
        target,
        ui.id().with(("property-row-switch", label)),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let flipped = enabled
        && (response.clicked()
            || (response.has_focus()
                && ui.input_mut(|input| {
                    input.consume_key(egui::Modifiers::NONE, egui::Key::Space)
                        || input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                })));
    let shown = if flipped { !on } else { on };
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, shown, label)
    });
    if ui.is_rect_visible(target) {
        crate::widgets::paint_switch(
            ui,
            target.center(),
            shown,
            enabled && response.hovered(),
            target,
        );
        theme::paint_focus_ring(ui, &response, target);
    }
    slot.close(ui);
    if flipped {
        response.mark_changed();
    }
    response
}

/// A property row whose value names something a press selects elsewhere, a
/// pin's net: the label in the label column, the name in the value column in
/// the code face, underlined under the pointer. `None` states `absent`
/// faintly and takes no press.
pub fn property_row_link(ui: &mut Ui, label: &str, name: Option<&str>, absent: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let (slot, _) = row_slot(ui, None, Sense::hover());
    row_label(ui, slot.label, label);
    let font = theme::mono(tokens::FS_1, FontWeight::Regular);
    let text = name.unwrap_or(absent);
    let shown = elide_text(ui, text, &font, slot.value.width());
    let galley = ui.painter().layout_no_wrap(shown, font, t.color.text);
    let text_rect = Rect::from_min_size(
        Pos2::new(
            slot.value.left(),
            slot.value.center().y - galley.size().y * 0.5,
        ),
        galley.size(),
    );
    let target = Rect::from_x_y_ranges(
        slot.value.left() - 3.0..=(text_rect.right() + 3.0).min(slot.value.right()),
        slot.rect.y_range(),
    )
    .shrink2(Vec2::new(0.0, 2.0));
    let response = ui.interact(
        target,
        ui.id().with(("property-row-link", label)),
        if name.is_some() {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Link,
            name.is_some(),
            format!("{label}, {text}"),
        )
    });
    if ui.is_rect_visible(slot.rect) {
        let lit = name.is_some() && response.hovered();
        if lit {
            ui.painter().rect_filled(target, t.radius, t.color.bg_hover);
        }
        let tone = if name.is_some() {
            t.color.text
        } else {
            t.color.text_faint
        };
        ui.painter().galley(text_rect.min, galley, tone);
        if lit {
            ui.painter().hline(
                text_rect.x_range(),
                text_rect.bottom() + 0.5,
                Stroke::new(1.0, t.color.text_dim),
            );
        }
        theme::paint_focus_ring(ui, &response, target);
    }
    slot.close(ui);
    if name.is_some() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// A read-only value with the actions that change it on its own row: the
/// value at the value column's edge, as [`super::property_row`] sets it, and
/// `buttons` at the field's trailing edge, in reading order. The value gives
/// up room to the buttons and is cut at its end. Returns each button's
/// response, in the order given.
pub fn property_row_actions(
    ui: &mut Ui,
    label: &str,
    value: &str,
    buttons: Vec<Button<'_>>,
) -> Vec<Response> {
    let t = Tokens::get(ui.ctx());
    let (slot, _) = field_slot(ui, None, Sense::hover());
    row_label(ui, slot.label, label);
    let field = slot.field();
    let buttons_left = trailing_width(ui, &buttons, ROW_ACTION_GAP)
        .map_or(field.right(), |width| {
            (field.right() - width).max(field.left())
        });
    let right = if buttons.is_empty() {
        field.right()
    } else {
        buttons_left - ROW_ACTION_GAP
    };
    if !value.is_empty() && ui.is_rect_visible(slot.rect) {
        let font = super::value_face(value);
        let shown = elide_text(ui, value, &font, (right - slot.value.left()).max(1.0));
        let galley = ui.painter().layout_no_wrap(shown, font, t.color.text);
        ui.painter().galley(
            Pos2::new(
                slot.value.left(),
                slot.value.center().y - galley.size().y * 0.5,
            ),
            galley,
            t.color.text,
        );
    }
    let responses = show_trailing(
        ui,
        Rect::from_x_y_ranges(buttons_left..=field.right(), field.y_range()),
        buttons,
        ROW_ACTION_GAP,
        field.height(),
    );
    slot.close(ui);
    responses
}

/// Space between two of a row's buttons.
const ROW_ACTION_GAP: f32 = 6.0;

/// A row of a list that names one thing a press picks out, an instance of a
/// selection or a pin on a net: `name` in the label column in the code face,
/// `value` muted in the value column, and the whole row lit under the
/// pointer.
pub fn property_row_select(ui: &mut Ui, name: &str, value: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let (slot, response) = row_slot(ui, None, Sense::click());
    let mono = theme::mono(tokens::FS_1, FontWeight::Regular);
    super::fit_label(ui, name, &mono);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            format!("{name}, {value}"),
        )
    });
    if ui.is_rect_visible(slot.rect) {
        if response.hovered() {
            ui.painter()
                .rect_filled(panel_bleed(ui, slot.rect), 0.0, t.color.bg_hover);
        }
        let shown = elide_text(ui, name, &mono, slot.label.width());
        ui.painter().with_clip_rect(slot.label).text(
            Pos2::new(slot.label.left(), slot.rect.center().y),
            Align2::LEFT_CENTER,
            shown,
            mono.clone(),
            t.color.text,
        );
        let shown = elide_text(ui, value, &mono, slot.value.width());
        ui.painter().with_clip_rect(slot.value).text(
            Pos2::new(slot.value.left(), slot.rect.center().y),
            Align2::LEFT_CENTER,
            shown,
            mono,
            t.color.text_dim,
        );
        theme::paint_focus_ring(ui, &response, panel_bleed(ui, slot.rect));
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The line under a refused field that says why: the problem's mark, then the
/// reason, both from the field's left edge, in the problem's colour. A
/// reason longer than the field wraps under itself, so all of it is read. It
/// takes no room when there is nothing to say.
pub fn field_refusal(ui: &mut Ui, reason: Option<&str>) {
    let Some(reason) = reason else {
        return;
    };
    let t = Tokens::get(ui.ctx());
    let columns = super::RowColumns::of(ui, None);
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let galley = ui.painter().layout(
        reason.to_owned(),
        font.clone(),
        t.color.err,
        (columns.value - PROBLEM_MARK_ADVANCE).max(1.0),
    );
    let line = property_row_height(ui);
    let one_line = ui
        .painter()
        .layout_no_wrap("Ag".to_owned(), font, t.color.err)
        .size()
        .y;
    let lead = ((line - one_line) * 0.5).max(0.0);
    let height = line.max(galley.size().y + 2.0 * lead);
    let (slot, response) = columns.allocate(ui, height, Sense::hover());
    super::body::after_row(ui, slot.rect.bottom());
    let left = slot.value.left();
    let top = slot.rect.top() + lead;
    let mark = Rect::from_center_size(
        Pos2::new(left + PROBLEM_MARK_SIDE * 0.5, top + one_line * 0.5),
        Vec2::splat(PROBLEM_MARK_SIDE),
    );
    paint_problem_mark(ui.painter(), mark, Problem::Failure);
    ui.painter().galley(
        Pos2::new(left + PROBLEM_MARK_ADVANCE, top),
        galley,
        t.color.err,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, reason));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Status);
        node.set_label(reason);
        node.set_live(egui::accesskit::Live::Polite);
    });
    let _ = response.on_hover_text(reason);
}
