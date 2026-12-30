//! The one way a menu opens: below the control pressed, at the pointer after
//! a right-click or where a key raised it, or where the caller places it.
//!
//! Every menu opens in [`menu_style`], so its rows stand at the kit's menu
//! row height one under the next and a separator takes
//! [`MENU_SEPARATOR_HEIGHT`], whichever kind of row the menu holds: an egui
//! button, a [`super::MenuRow`], a [`super::menu_button`] submenu row, or a
//! row the caller paints at [`MENU_ROW_HEIGHT`].
//!
//! An open menu owns the keyboard (see [`keyboard`]): the arrows walk its
//! rows, Space and Enter press the row they reach, and Escape closes it.

mod keyboard;

pub(crate) use keyboard::walk_rows;

use egui::containers::menu::MenuState;
use egui::{
    Align, Context, Frame, Id, InnerResponse, LayerId, Layout, Popup, PopupAnchor,
    PopupCloseBehavior, PopupKind, Pos2, Rect, RectAlign, Response, ScrollArea, Sense,
    SetOpenCommand, Stroke, Style, Tooltip, Ui, WidgetInfo, WidgetText, WidgetType, vec2,
};

use crate::tokens::{MENU_ROW_HEIGHT, MENU_SEPARATOR_HEIGHT, Tokens};

/// From a painted separator's ends to the row's edges.
const SEPARATOR_INSET: f32 = 5.0;

/// From the menu's edge to the reason a row beside it gives.
const REASON_GAP: f32 = 4.0;

/// egui's menu style, with the rows at [`MENU_ROW_HEIGHT`] and no gap
/// between them, under a pointer or a finger.
pub fn menu_style(style: &mut Style) {
    egui::containers::menu::menu_style(style);
    style.spacing.interact_size.y = MENU_ROW_HEIGHT;
    style.spacing.item_spacing.y = 0.0;
}

/// A menu about to open: an egui [`Popup`] whose rows the keyboard walks
/// while it is open. The builder methods are the popup's own.
#[must_use = "a menu shows only when `show` is called"]
pub struct MenuPopup<'a> {
    popup: Popup<'a>,
}

impl<'a> MenuPopup<'a> {
    const fn new(popup: Popup<'a>) -> Self {
        Self { popup }
    }

    fn map(self, change: impl FnOnce(Popup<'a>) -> Popup<'a>) -> Self {
        Self::new(change(self.popup))
    }

    pub fn id(self, id: Id) -> Self {
        self.map(|popup| popup.id(id))
    }

    pub fn width(self, width: f32) -> Self {
        self.map(|popup| popup.width(width))
    }

    pub fn frame(self, frame: Frame) -> Self {
        self.map(|popup| popup.frame(frame))
    }

    pub fn layout(self, layout: Layout) -> Self {
        self.map(|popup| popup.layout(layout))
    }

    pub fn gap(self, gap: f32) -> Self {
        self.map(|popup| popup.gap(gap))
    }

    pub fn align(self, align: RectAlign) -> Self {
        self.map(|popup| popup.align(align))
    }

    pub fn align_alternatives(self, alternatives: &'a [RectAlign]) -> Self {
        self.map(|popup| popup.align_alternatives(alternatives))
    }

    pub fn anchor(self, anchor: impl Into<PopupAnchor>) -> Self {
        self.map(|popup| popup.anchor(anchor))
    }

    pub fn at_position(self, position: Pos2) -> Self {
        self.map(|popup| popup.at_position(position))
    }

    pub fn close_behavior(self, close_behavior: PopupCloseBehavior) -> Self {
        self.map(|popup| popup.close_behavior(close_behavior))
    }

    pub fn open(self, open: bool) -> Self {
        self.map(|popup| popup.open(open))
    }

    pub fn open_bool(self, open: &'a mut bool) -> Self {
        self.map(|popup| popup.open_bool(open))
    }

    pub fn open_memory(self, set_state: impl Into<Option<SetOpenCommand>>) -> Self {
        self.map(|popup| popup.open_memory(set_state))
    }

    /// The popup's id, under which egui keeps whether it is open.
    pub fn get_id(&self) -> Id {
        self.popup.get_id()
    }

    /// Show the menu's rows if it is open, then answer the keys none of
    /// them took.
    pub fn show<R>(self, content: impl FnOnce(&mut Ui) -> R) -> Option<InnerResponse<R>> {
        self.popup.show(|ui| {
            let inner = content(ui);
            walk_rows(ui);
            inner
        })
    }
}

/// Whether a menu or a list was open in the last pass, however it is kept
/// open. egui's own answer, [`Popup::is_any_open`], is of the popups whose
/// state it keeps, and leaves out one its page opens and closes.
pub fn menu_was_open(ctx: &Context) -> bool {
    ctx.viewport(|viewport| {
        let mut layers = viewport.prev_pass.layers.values();
        layers.any(|layer| !layer.open_popups.is_empty())
    })
}

/// The menu a press on `response` opens below it, and closes again.
pub fn menu_popup<'a>(response: &Response) -> MenuPopup<'a> {
    MenuPopup::new(Popup::menu(response).style(menu_style))
}

/// A menu the caller opens and places: at `anchor`, on `layer_id`, under
/// `id`.
pub fn menu_popup_at<'a>(
    id: Id,
    ctx: Context,
    anchor: impl Into<PopupAnchor>,
    layer_id: LayerId,
) -> MenuPopup<'a> {
    MenuPopup::new(
        Popup::new(id, ctx, anchor, layer_id)
            .kind(PopupKind::Menu)
            .layout(Layout::top_down_justified(Align::Min))
            .style(menu_style),
    )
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
pub fn context_menu_popup<'a>(response: &Response) -> MenuPopup<'a> {
    let id = raised_at_id(Popup::default_response_id(response));
    if response.secondary_clicked() {
        response.ctx.data_mut(|data| data.remove_temp::<Pos2>(id));
    }
    raised_or_at_pointer(response, id)
}

/// A list row's context menu: after a right-click it opens at the
/// pointer's left-right place but under the row, so the row it acts on
/// stays whole above it, its name included; where the keyboard raised it if
/// a key did.
pub fn row_menu_popup<'a>(response: &Response) -> MenuPopup<'a> {
    let id = raised_at_id(Popup::default_response_id(response));
    if response.secondary_clicked() {
        let under = response
            .interact_pointer_pos()
            .map(|pointer| Pos2::new(pointer.x, response.rect.bottom()));
        response.ctx.data_mut(|data| match under {
            Some(at) => {
                data.insert_temp(id, at);
            }
            None => {
                data.remove_temp::<Pos2>(id);
            }
        });
    }
    raised_or_at_pointer(response, id)
}

/// `response`'s context menu at the place kept under `id`, or at the
/// pointer where none is kept.
fn raised_or_at_pointer<'a>(response: &Response, id: Id) -> MenuPopup<'a> {
    let popup = Popup::context_menu(response).style(menu_style);
    MenuPopup::new(match response.ctx.data(|data| data.get_temp::<Pos2>(id)) {
        Some(position) => popup.at_position(position),
        None => popup,
    })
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

/// Why a menu's greyed row is greyed, said where it covers no other row.
pub trait MenuRowReason: Sized {
    /// Say `reason` as [`say_menu_row_reason`] does, if this row is greyed
    /// (it takes no press).
    fn menu_row_reason(self, reason: impl Into<WidgetText>) -> Self;
}

impl MenuRowReason for Response {
    fn menu_row_reason(self, reason: impl Into<WidgetText>) -> Self {
        let greyed = !self.enabled() || !self.sense.senses_click();
        if greyed {
            say_menu_row_reason(&self, reason);
        }
        self
    }
}

/// Say `reason`, why the greyed menu row `row` is greyed, beside the menu
/// and level with the row, so the rows under it stay readable and
/// pressable; where the window leaves no room on the menu's right, it stands
/// on its left. It is said while the pointer rests on the row, while the
/// row holds the keyboard's focus, and after a press on the row until the
/// pointer moves off it or presses again: a tap leaves no pointer resting,
/// and the keyboard none at all. A press on the row does nothing else: the
/// menu stays open, so the reason stays to be read.
pub fn say_menu_row_reason(row: &Response, reason: impl Into<WidgetText>) {
    let pressed_id = row.id.with("menu row reason: pressed");
    let (pressed, pointer) = row.ctx.input(|input| {
        (
            input
                .pointer
                .any_pressed()
                .then(|| input.pointer.press_origin())
                .flatten(),
            input.pointer.hover_pos(),
        )
    });
    let pressed_here = match (pressed, pointer) {
        (Some(origin), _) => {
            row.rect.contains(origin) && row.ctx.layer_id_at(origin) == Some(row.layer_id)
        }
        (None, Some(at)) if !row.rect.contains(at) => false,
        (None, _) => row
            .ctx
            .data(|data| data.get_temp::<bool>(pressed_id))
            .unwrap_or(false),
    };
    let released_here = row.ctx.input(|input| input.pointer.any_click())
        && pointer.is_some_and(|at| {
            row.rect.contains(at) && row.ctx.layer_id_at(at) == Some(row.layer_id)
        });
    if released_here {
        hold_menu_open(&row.ctx, row.layer_id.id);
    }
    row.ctx.data_mut(|data| {
        if pressed_here {
            data.insert_temp(pressed_id, true);
        } else {
            data.remove::<bool>(pressed_id);
        }
    });
    let open = pressed_here || row.has_focus() || Tooltip::should_show_tooltip(row, true);
    let menu = row
        .ctx
        .memory(|memory| memory.area_rect(row.layer_id.id))
        .unwrap_or(row.rect);
    let beside = Rect::from_x_y_ranges(menu.x_range(), row.rect.y_range());
    let mut tooltip = Tooltip::for_widget(row);
    tooltip.popup = tooltip
        .popup
        .open(open)
        .anchor(beside)
        .align(RectAlign::RIGHT_START)
        .align_alternatives(&[RectAlign::LEFT_START])
        .gap(REASON_GAP);
    let reason = reason.into();
    tooltip.show(|ui| {
        ui.set_max_width(ui.spacing().tooltip_width);
        ui.label(reason);
    });
}

/// Keep the menu drawn on the layer `menu` open through the press this pass
/// that would close it. egui closes a menu on any press inside it but one
/// while a submenu of it stands open, so a submenu nothing draws stands open
/// for this pass alone.
fn hold_menu_open(ctx: &Context, menu: Id) {
    let held = menu.with("held open by a greyed row");
    MenuState::mark_shown(ctx, held);
    MenuState::from_id(ctx, menu, |state| state.open_item = Some(held));
}

/// A separator between the rows of a menu whose rows the caller paints: a
/// rule across the row, inset from its ends, centred in
/// [`MENU_SEPARATOR_HEIGHT`].
pub fn menu_separator(ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    // A menu is as wide as its rows need, which its first pass measures: a
    // line that asked for all the room there would widen every menu to it.
    let width = if ui.is_sizing_pass() {
        0.0
    } else {
        ui.available_width()
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, MENU_SEPARATOR_HEIGHT), Sense::hover());
    response.widget_info(|| WidgetInfo::new(WidgetType::Other));
    ui.painter().hline(
        (rect.left() + SEPARATOR_INSET)..=(rect.right() - SEPARATOR_INSET),
        ui.painter().round_to_pixel_center(rect.center().y),
        Stroke::new(1.0, t.color.border),
    );
}

#[cfg(test)]
mod tests;
