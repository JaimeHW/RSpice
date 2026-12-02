//! The one way a menu opens: below the control pressed, at the pointer after
//! a right-click or where a key raised it, or where the caller places it.
//!
//! Every menu opens in [`menu_style`], so its rows stand at the kit's menu
//! row height one under the next and a separator takes
//! [`MENU_SEPARATOR_HEIGHT`], whichever kind of row the menu holds: an egui
//! button, a [`super::MenuRow`], a [`super::menu_button`] submenu row, or a
//! row the caller paints at [`crate::tokens::Metrics::menu_row_height`].

use egui::{
    Align, Context, Id, LayerId, Layout, Popup, PopupAnchor, PopupKind, Pos2, Response, ScrollArea,
    Sense, Stroke, Style, Ui, WidgetInfo, WidgetType, vec2,
};

use crate::tokens::{MENU_ROW_HEIGHT, MENU_SEPARATOR_HEIGHT, TOUCH_TARGET, Tokens};

/// From a painted separator's ends to the row's edges.
const SEPARATOR_INSET: f32 = 5.0;

/// egui's menu style, with the rows at [`MENU_ROW_HEIGHT`] and no gap
/// between them under a fine pointer. Under a coarse pointer every size
/// stays the theme's: a row there is a finger's target.
pub fn menu_style(style: &mut Style) {
    egui::containers::menu::menu_style(style);
    if style.spacing.interact_size.y >= TOUCH_TARGET {
        return;
    }
    style.spacing.interact_size.y = MENU_ROW_HEIGHT;
    style.spacing.item_spacing.y = 0.0;
}

/// The menu a press on `response` opens below it, and closes again.
pub fn menu_popup<'a>(response: &Response) -> Popup<'a> {
    Popup::menu(response).style(menu_style)
}

/// A menu the caller opens and places: at `anchor`, on `layer_id`, under
/// `id`.
pub fn menu_popup_at<'a>(
    id: Id,
    ctx: Context,
    anchor: impl Into<PopupAnchor>,
    layer_id: LayerId,
) -> Popup<'a> {
    Popup::new(id, ctx, anchor, layer_id)
        .kind(PopupKind::Menu)
        .layout(Layout::top_down_justified(Align::Min))
        .style(menu_style)
}

fn raised_at_id(popup_id: Id) -> Id {
    popup_id.with("raised at")
}

/// Open `response`'s context menu at `position`, for a key that raises it
/// where no pointer says where.
pub fn raise_context_menu(response: &Response, position: Pos2) {
    let popup_id = Popup::default_response_id(response);
    response
        .ctx
        .data_mut(|data| data.insert_temp(raised_at_id(popup_id), position));
    Popup::open_id(&response.ctx, popup_id);
}

/// `response`'s context menu: where the keyboard raised it if a key did, and
/// at the pointer after a right-click.
pub fn context_menu_popup<'a>(response: &Response) -> Popup<'a> {
    let id = raised_at_id(Popup::default_response_id(response));
    if response.secondary_clicked() {
        response.ctx.data_mut(|data| data.remove_temp::<Pos2>(id));
    }
    let popup = Popup::context_menu(response).style(menu_style);
    match response.ctx.data(|data| data.get_temp::<Pos2>(id)) {
        Some(position) => popup.at_position(position),
        None => popup,
    }
}

/// The scroll area a menu's rows stand in: as tall as the rows,
/// `rows_height`, and scrolling only when they are taller than
/// `max_height`, the room the window leaves the menu.
///
/// egui lays a popup out in a 400 pt area the first time it opens and keeps
/// the height it took from one frame, and one opening, to the next. A scroll
/// area that only caps its height therefore stays at 400 pt, or at the
/// height of a shorter menu shown in the same place before, and scrolls rows
/// there is room for; the floor here gives it its rows' height every frame.
/// Shorter rows than `rows_height` shrink it to theirs.
pub fn menu_scroll_area(rows_height: f32, max_height: f32) -> ScrollArea {
    let max_height = max_height.max(1.0);
    ScrollArea::vertical()
        .max_height(max_height)
        .min_scrolled_height(rows_height.clamp(1.0, max_height))
}

/// A separator between the rows of a menu whose rows the caller paints: a
/// rule across the row, inset from its ends, centred in
/// [`MENU_SEPARATOR_HEIGHT`].
pub fn menu_separator(ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), MENU_SEPARATOR_HEIGHT),
        Sense::hover(),
    );
    response.widget_info(|| WidgetInfo::new(WidgetType::Other));
    ui.painter().hline(
        (rect.left() + SEPARATOR_INSET)..=(rect.right() - SEPARATOR_INSET),
        ui.painter().round_to_pixel_center(rect.center().y),
        Stroke::new(1.0, t.color.border),
    );
}

#[cfg(test)]
mod tests;
