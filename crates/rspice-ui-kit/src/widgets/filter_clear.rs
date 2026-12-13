//! The one search and filter field, and the way out of it.
//!
//! A search or filter is the compact standard field wherever it stands: one
//! control tall, as wide as its place gives it, a magnifier in its left inset
//! that says what the field is for, and the mark that empties it once it
//! holds a query. Never a full-width tall box.

use egui::{Id, Key, Modifiers, Rect, Response, Sense, TextEdit, Ui, Vec2, pos2};

use super::{name_control, text_field};
use crate::panels::WorkbenchIcon;
use crate::theme;
use crate::tokens::Tokens;

/// From a search field's left edge to its text: the magnifier's room.
const SEARCH_TEXT_LEFT: i8 = 29;
/// The magnifier's centre from the field's left edge, and its side.
const SEARCH_MARK_LEFT: f32 = 15.0;
const SEARCH_MARK_SIDE: f32 = 16.0;
/// The right inset of a search field with nothing to clear.
const SEARCH_TEXT_RIGHT: i8 = 8;

/// The search and filter field: `width` wide and one control tall, the
/// magnifier in its left inset, `hint` in the faint tone while it is empty,
/// and [`filter_field_clear`]'s mark once it holds a query. `name` is what
/// assistive technology calls it.
pub fn search_field(
    ui: &mut Ui,
    id: Id,
    name: &str,
    hint: &str,
    width: f32,
    query: &mut String,
) -> Response {
    let t = Tokens::get(ui.ctx());
    // egui fades the body tone for a hint; the palette's tertiary text keeps
    // its contrast on the field.
    let restored = ui.visuals_mut().weak_text_color.replace(t.color.text_faint);
    // The text gives way to the clear mark rather than running under it.
    let right = if query.is_empty() {
        SEARCH_TEXT_RIGHT
    } else {
        FILTER_CLEAR_INSET
    };
    // No margin above or below the text: the field is the row's control
    // height and centres its text, and a margin would stand a field in a
    // short row taller than the controls beside it.
    let field = text_field(
        ui,
        TextEdit::singleline(query)
            .id(id)
            .hint_text(hint)
            .font(theme::field_sans())
            .margin(egui::Margin {
                left: SEARCH_TEXT_LEFT,
                right,
                top: 0,
                bottom: 0,
            }),
        width,
    );
    ui.visuals_mut().weak_text_color = restored;
    name_control(ui, &field, name);
    WorkbenchIcon::Search.paint(
        ui.painter(),
        Rect::from_center_size(
            pos2(field.rect.left() + SEARCH_MARK_LEFT, field.rect.center().y),
            Vec2::splat(SEARCH_MARK_SIDE),
        ),
        t.color.text_faint,
    );
    filter_field_clear(ui, &field, query);
    field
}

/// The right inset a field keeps for [`filter_field_clear`], so its text ends
/// before the control that empties it.
pub const FILTER_CLEAR_INSET: i8 = 26;
/// The control's hit target: the field's own height less its border, so the
/// whole right inset answers the pointer.
const FILTER_CLEAR_TARGET: f32 = 22.0;
/// The crossing strokes inside that target.
const FILTER_CLEAR_MARK: f32 = 13.0;

/// Empties `query` from the mark in `field`'s right inset, or on Escape.
///
/// An empty field draws nothing and keeps its hands off the press, so Escape
/// goes on meaning "put the tool away" everywhere else. egui surrenders a text
/// field's focus on Escape on its own, so that press is one gesture: the query
/// goes and the keyboard comes back out. The pointer leaves the reader in the
/// field it just emptied.
pub fn filter_field_clear(ui: &mut Ui, field: &Response, query: &mut String) {
    if query.is_empty() {
        return;
    }
    let centre = egui::pos2(
        field.rect.right() - f32::from(FILTER_CLEAR_INSET) * 0.5 - 2.0,
        field.rect.center().y,
    );
    let cleared = clear_mark(ui, field.id.with("clear"), centre, "Clear the filter");
    // `lost_focus` as well as `has_focus`: egui takes the focus off a text
    // field the moment it reads the Escape, so by the time the field is
    // painted the press has already cost it the focus it is being asked about.
    let escaped = (field.has_focus() || field.lost_focus())
        && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
    if cleared || escaped {
        query.clear();
    }
    if cleared {
        field.request_focus();
    }
}

/// The mark that empties a field or a filter, centred on `centre`, which
/// assistive technology calls `name`. Returns whether it was pressed.
///
/// The mark is [`WorkbenchIcon::Close`], the same crossing strokes every other
/// dismissal in the workbench paints, rather than a `\u{2715}` set in text, so it
/// matches them stroke for stroke whichever face holds the character.
pub(super) fn clear_mark(ui: &Ui, id: Id, centre: egui::Pos2, name: &str) -> bool {
    let t = Tokens::get(ui.ctx());
    let rect = Rect::from_center_size(centre, Vec2::splat(FILTER_CLEAR_TARGET));
    let response = ui.interact(rect, id, Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), name));
    WorkbenchIcon::Close.paint(
        ui.painter(),
        egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(FILTER_CLEAR_MARK)),
        if response.hovered() || response.has_focus() {
            t.color.text
        } else {
            t.color.text_faint
        },
    );
    theme::paint_focus_ring(ui, &response, rect);
    response.clicked()
}
