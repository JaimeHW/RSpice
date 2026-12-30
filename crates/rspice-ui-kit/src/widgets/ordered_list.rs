//! One ordered list of names, a row to each: the views a cell is looked for
//! in, first match wins. A row is its grip, its place, its name, a tick box
//! and a ×; below the last one a button as wide as the list adds a name from
//! the ones it does not hold.
//!
//! The pointer drags a row by its grip. The keyboard walks the rows, one Tab
//! stop each: Alt+Up and Alt+Down move the row it is on, Space ticks it and
//! Delete takes it out. A right-click offers the same moves by name.

use egui::{Key, Modifiers, Rect, Response, Sense, Stroke, Ui, WidgetInfo, WidgetType, pos2, vec2};

use super::{
    Button, CHECK_BOX_SIDE, CheckState, MenuRowReason as _, mark_response_disabled, menu_popup,
    menu_scroll_area, menu_was_open, paint_check_box, pressed_while_disabled, raise_context_menu,
    refuse_press, row_menu_popup,
};
use crate::icons::Icon;
use crate::input::{menu_key_pressed, take_delete_key};
use crate::panels::{PANEL_ROW_H, elide_text};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, MENU_ROW_HEIGHT, SP_4, Tokens};

/// The room the grip's dots stand in, before a row's place.
const GRIP_W: f32 = 12.0;
/// The side of a row's ×.
const REMOVE_ICON: f32 = 11.0;
/// How many names the list of names to add shows before it scrolls.
const ADDABLE_SHOWN: f32 = 12.0;

/// A change to the names of the list or their order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderedListEdit {
    /// Take the name at `from` to the place `to`, the names between moving
    /// up or down by one.
    Move {
        from: usize,
        to: usize,
    },
    Remove(usize),
    Add(String),
}

impl OrderedListEdit {
    /// Apply the edit to `names`. Returns whether the list changed: a place
    /// the list does not have, or a name it already holds, changes nothing.
    pub fn apply(&self, names: &mut Vec<String>) -> bool {
        match self {
            Self::Move { from, to } if from != to && *from < names.len() && *to < names.len() => {
                let name = names.remove(*from);
                names.insert(*to, name);
                true
            }
            Self::Remove(index) if *index < names.len() => {
                names.remove(*index);
                true
            }
            Self::Add(name) if !name.is_empty() && !holds(names, name) => {
                names.push(name.clone());
                true
            }
            _ => false,
        }
    }
}

/// What the reader did to the list this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderedListAction {
    Edit(OrderedListEdit),
    /// The tick box of the name at `index` was set to `on`.
    Tick {
        index: usize,
        on: bool,
    },
}

/// A first row in words, for what the order tries before its names. It is
/// not one of the names, so it neither moves nor goes.
#[derive(Debug, Clone, Copy)]
pub struct OrderedListLead<'a> {
    pub words: &'a str,
    pub tick: CheckState,
    /// What its tick box says, where a tick alone does not.
    pub tip: &'a str,
}

/// The column of tick boxes.
#[derive(Debug, Clone, Copy)]
pub struct OrderedListTick<'a> {
    /// The column's head.
    pub head: &'a str,
    /// What a tick does, said before the row's name: "Stop at".
    pub verb: &'a str,
    /// What a tick means, said over the head.
    pub tip: &'a str,
}

/// An ordered list of names, drawn over the caller's.
#[derive(Debug, Clone, Copy)]
pub struct OrderedList<'a> {
    pub id: &'a str,
    /// What the list is, at its head's left.
    pub title: &'a str,
    /// What one name is called: "View".
    pub entry: &'a str,
    pub lead: Option<OrderedListLead<'a>>,
    pub names: &'a [String],
    pub tick: OrderedListTick<'a>,
    /// The names whose box is ticked.
    pub ticked: &'a [String],
    /// The names the list can add; the ones it already holds are left out.
    pub addable: &'a [String],
    /// The words of the button that adds one: "Add view".
    pub add: &'a str,
    /// Why nothing can be added, while the list holds every name there is.
    pub all_added: &'a str,
    /// Why the only name of the list cannot be taken out, where the list may
    /// not be empty.
    pub keeps_one: Option<&'a str>,
    /// Whether the list changes; else it states its names and their ticks.
    pub editable: bool,
}

/// Whether `names` holds `name`, in any case.
fn holds(names: &[String], name: &str) -> bool {
    names.iter().any(|held| held.eq_ignore_ascii_case(name))
}

/// Where the parts of a row stand.
#[derive(Clone, Copy)]
struct Columns {
    row_h: f32,
    /// The right edge of a row's place.
    place_right: f32,
    name_left: f32,
    name_right: f32,
    tick: egui::Rangef,
    /// The ×'s room, while the list changes.
    remove: Option<egui::Rangef>,
}

impl OrderedList<'_> {
    /// Draw the list across the room it is given.
    pub fn show(&self, ui: &mut Ui) -> Option<OrderedListAction> {
        let id = ui.id().with(("ordered-list", self.id));
        let mut action = None;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            let columns = self.columns(ui);
            self.head(ui, &columns);
            if let Some(lead) = &self.lead {
                self.lead_row(ui, &columns, lead);
            }
            let top = ui.cursor().top();
            for index in 0..self.names.len() {
                if let Some(asked) = self.row(ui, id, &columns, index, top) {
                    action = Some(asked);
                }
            }
            if self.editable {
                ui.add_space(SP_4);
                if let Some(name) = self.add_button(ui) {
                    action = Some(OrderedListAction::Edit(OrderedListEdit::Add(name)));
                }
            }
        });
        action
    }

    fn columns(&self, ui: &Ui) -> Columns {
        let t = Tokens::get(ui.ctx());
        let row_h = if t.metrics.is_touch() {
            t.metrics.touch_target()
        } else {
            PANEL_ROW_H
        };
        let measure = |text: String, font: egui::FontId| {
            ui.painter()
                .layout_no_wrap(text, font, egui::Color32::PLACEHOLDER)
                .size()
                .x
                .ceil()
        };
        let span = ui.available_rect_before_wrap().x_range();
        let rows = self.names.len() + usize::from(self.lead.is_some());
        let place_w = measure(rows.max(1).to_string(), place_font());
        let grip_w = if self.editable { GRIP_W } else { 0.0 };
        let place_right = span.min + grip_w + place_w;
        let remove = self
            .editable
            .then(|| egui::Rangef::new(span.max - row_h, span.max));
        let tick_right = remove.map_or(span.max, |remove| remove.min);
        let tick_w = measure(self.tick.head.to_owned(), head_font())
            .max(CHECK_BOX_SIDE)
            .max(if t.metrics.is_touch() { row_h } else { 0.0 });
        let tick = egui::Rangef::new(tick_right - tick_w, tick_right);
        Columns {
            row_h,
            place_right,
            name_left: place_right + SP_4,
            name_right: tick.min - SP_4,
            tick,
            remove,
        }
    }

    /// The head: what the list is, and over the tick boxes what a tick does.
    fn head(&self, ui: &mut Ui, columns: &Columns) {
        let t = Tokens::get(ui.ctx());
        let (rect, title) =
            ui.allocate_exact_size(vec2(ui.available_width(), PANEL_ROW_H), Sense::hover());
        title.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, self.title));
        let words = elide_text(
            ui,
            self.title,
            &head_font(),
            columns.tick.min - SP_4 - rect.left(),
        );
        ui.painter().text(
            pos2(rect.left(), rect.center().y),
            egui::Align2::LEFT_CENTER,
            words,
            head_font(),
            t.color.text_dim,
        );
        let head = Rect::from_x_y_ranges(columns.tick, rect.y_range());
        let tick = ui.interact(head, title.id.with("tick head"), Sense::hover());
        tick.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, self.tick.head));
        ui.painter().text(
            head.center(),
            egui::Align2::CENTER_CENTER,
            self.tick.head,
            head_font(),
            t.color.text_dim,
        );
        if !self.tick.tip.is_empty() {
            tick.on_hover_text(self.tick.tip);
        }
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            Stroke::new(1.0, t.color.border),
        );
    }

    /// The first row, in words: its place and its tick, neither to change.
    fn lead_row(&self, ui: &mut Ui, columns: &Columns, lead: &OrderedListLead<'_>) {
        let t = Tokens::get(ui.ctx());
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), columns.row_h), Sense::hover());
        response.widget_info(|| {
            WidgetInfo::labeled(
                WidgetType::Label,
                true,
                format!("{} 1: {}", self.entry, lead.words),
            )
        });
        self.paint_place(ui, columns, rect, 1);
        self.paint_name(
            ui,
            columns,
            rect,
            &response,
            lead.words,
            theme::field_sans(),
            t.color.text_dim,
        );
        let tick = self.tick_box(ui, columns, rect, response.id, lead.words, lead.tick, false);
        if !lead.tip.is_empty() {
            tick.on_hover_text(lead.tip);
        }
        rule(ui, rect);
    }

    /// One name's row. `top` is where the first name's row starts, which a
    /// drag measures its place from.
    fn row(
        &self,
        ui: &mut Ui,
        list: egui::Id,
        columns: &Columns,
        index: usize,
        top: f32,
    ) -> Option<OrderedListAction> {
        let t = Tokens::get(ui.ctx());
        let name = self.names[index].as_str();
        let count = self.names.len();
        let place = index + 1 + usize::from(self.lead.is_some());
        let ticked = holds(self.ticked, name);
        // Kept under the name, so the row a key moved keeps the keyboard.
        let id = list.with(name.to_ascii_lowercase());
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), columns.row_h));
        let mut action = None;
        if self.editable && ui.memory(|memory| memory.has_focus(id)) && !menu_was_open(ui.ctx()) {
            action = self.keys(ui, list, id, index, ticked);
        }
        let sense = if self.editable && ui.is_enabled() {
            Sense::click()
        } else {
            Sense::hover()
        };
        let response = ui.interact(rect, id, sense);
        response.widget_info(|| {
            WidgetInfo::labeled(
                WidgetType::Label,
                ui.is_enabled(),
                format!("{} {place}: {name}", self.entry),
            )
        });
        if response.clicked() {
            response.request_focus();
        }
        self.paint_place(ui, columns, rect, place);
        self.paint_name(
            ui,
            columns,
            rect,
            &response,
            name,
            theme::field_mono(),
            t.color.text,
        );
        let boxed = self.tick_box(ui, columns, rect, id, name, ticked.into(), self.editable);
        if boxed.clicked() {
            action = Some(OrderedListAction::Tick { index, on: !ticked });
        }
        if self.editable {
            if let Some(to) = self.grip(ui, columns, rect, id, index, top) {
                action = Some(moved(index, to));
            }
            if self.remove(ui, columns, rect, id, name) {
                action = Some(OrderedListAction::Edit(OrderedListEdit::Remove(index)));
            }
            if response.has_focus() && menu_key_pressed(ui.ctx()) {
                raise_context_menu(&response, pos2(columns.name_left, rect.bottom()));
            }
            if let Some(chosen) = self.menu(&response, index, count) {
                action = Some(chosen);
            }
            theme::paint_focus_ring(ui, &response, rect);
        }
        rule(ui, rect);
        action
    }

    /// Why no row can be taken out: the list holds one name and may not be
    /// empty.
    fn kept(&self) -> Option<&str> {
        self.keeps_one.filter(|_| self.names.len() == 1)
    }

    /// The keys a row that has the keyboard answers.
    fn keys(
        &self,
        ui: &Ui,
        list: egui::Id,
        row: egui::Id,
        index: usize,
        ticked: bool,
    ) -> Option<OrderedListAction> {
        let (up, down, tick) = ui.input_mut(|input| {
            (
                input.consume_key(Modifiers::ALT, Key::ArrowUp),
                input.consume_key(Modifiers::ALT, Key::ArrowDown),
                input.consume_key(Modifiers::NONE, Key::Space),
            )
        });
        if up || down {
            theme::note_keyboard_focus(ui.ctx());
            // The arrow moves the row, not the keyboard to the row beside it.
            ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
        }
        if up && index > 0 {
            return Some(moved(index, index - 1));
        }
        if down && index + 1 < self.names.len() {
            return Some(moved(index, index + 1));
        }
        if tick {
            return Some(OrderedListAction::Tick { index, on: !ticked });
        }
        if !take_delete_key(ui.ctx()) {
            return None;
        }
        if let Some(reason) = self.kept() {
            refuse_press(ui.ctx(), reason);
            return None;
        }
        // The keyboard goes on to the row that takes this one's place.
        let next = self
            .names
            .get(index + 1)
            .or_else(|| self.names.get(index.checked_sub(1)?));
        if let Some(next) = next {
            ui.memory_mut(|memory| {
                memory.surrender_focus(row);
                memory.request_focus(list.with(next.to_ascii_lowercase()));
            });
        }
        Some(OrderedListAction::Edit(OrderedListEdit::Remove(index)))
    }

    fn paint_place(&self, ui: &Ui, columns: &Columns, rect: Rect, place: usize) {
        ui.painter().text(
            pos2(columns.place_right, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            place.to_string(),
            place_font(),
            Tokens::get(ui.ctx()).color.text_dim,
        );
    }

    /// A row's name, cut to its room; the whole of a cut one is its tip.
    #[expect(
        clippy::too_many_arguments,
        reason = "one row's place, words, face and ink"
    )]
    fn paint_name(
        &self,
        ui: &Ui,
        columns: &Columns,
        rect: Rect,
        row: &Response,
        name: &str,
        font: egui::FontId,
        ink: egui::Color32,
    ) {
        let shown = elide_text(ui, name, &font, columns.name_right - columns.name_left);
        let cut = shown != name;
        ui.painter().text(
            pos2(columns.name_left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            shown,
            font,
            ink,
        );
        if cut {
            row.clone().on_hover_text(name);
        }
    }

    /// A row's tick box. The keyboard ticks it from the row, so the box
    /// itself is no Tab stop.
    #[expect(
        clippy::too_many_arguments,
        reason = "one box's row, name, state and whether it changes"
    )]
    fn tick_box(
        &self,
        ui: &Ui,
        columns: &Columns,
        rect: Rect,
        row: egui::Id,
        name: &str,
        state: CheckState,
        editable: bool,
    ) -> Response {
        let enabled = editable && ui.is_enabled();
        let target = Rect::from_x_y_ranges(columns.tick, rect.y_range());
        let response = ui.interact(
            target,
            row.with("tick"),
            if enabled {
                Sense::CLICK
            } else {
                Sense::hover()
            },
        );
        response.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::Checkbox,
                enabled,
                state == CheckState::On,
                format!("{} {name}", self.tick.verb),
            )
        });
        if state == CheckState::Mixed {
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_toggled(egui::accesskit::Toggled::Mixed);
            });
        }
        paint_check_box(
            ui.painter(),
            Rect::from_center_size(target.center(), egui::Vec2::splat(CHECK_BOX_SIDE)),
            state,
            enabled,
            response.hovered(),
        );
        response
    }

    /// A row's grip: the dots and the row's place take the drag, and a line
    /// shows where a release puts the row.
    fn grip(
        &self,
        ui: &Ui,
        columns: &Columns,
        rect: Rect,
        row: egui::Id,
        index: usize,
        top: f32,
    ) -> Option<usize> {
        let count = self.names.len();
        if count < 2 || !ui.is_enabled() {
            return None;
        }
        let t = Tokens::get(ui.ctx());
        let target = Rect::from_x_y_ranges(rect.left()..=columns.place_right, rect.y_range());
        let response = ui.interact(target, row.with("grip"), Sense::DRAG);
        let label = format!("Drag to move {}", self.names[index]);
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Other, true, &label));
        let active = response.dragged_by(egui::PointerButton::Primary);
        let dropped = response.drag_stopped_by(egui::PointerButton::Primary);
        let ink = if active {
            t.color.accent
        } else if response.hovered() {
            t.color.text
        } else {
            t.color.text_faint
        };
        for x in [rect.left() + 2.0, rect.left() + 6.0] {
            for y in [-4.0, 0.0, 4.0] {
                ui.painter()
                    .circle_filled(pos2(x, rect.center().y + y), 1.0, ink);
            }
        }
        response.on_hover_and_drag_cursor(if active {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        });
        if !(active || dropped) {
            return None;
        }
        let pointer = ui.input(|input| input.pointer.interact_pos())?;
        let to = (((pointer.y - top) / columns.row_h).floor().max(0.0) as usize).min(count - 1);
        if to == index {
            return None;
        }
        if dropped {
            return Some(to);
        }
        let edge = to + usize::from(to > index);
        ui.painter().hline(
            rect.x_range(),
            top + edge as f32 * columns.row_h,
            Stroke::new(2.0, t.color.accent),
        );
        None
    }

    /// A row's ×, off on the only name with why. Delete does the same from
    /// the row, so the × itself is no Tab stop.
    fn remove(&self, ui: &Ui, columns: &Columns, rect: Rect, row: egui::Id, name: &str) -> bool {
        let Some(room) = columns.remove else {
            return false;
        };
        let c = Tokens::get(ui.ctx()).color;
        let kept = self.kept();
        let enabled = kept.is_none() && ui.is_enabled();
        let target = Rect::from_x_y_ranges(room, rect.y_range());
        let mut response = ui.interact(
            target,
            row.with("remove"),
            if enabled {
                Sense::CLICK
            } else {
                Sense::hover()
            },
        );
        if !enabled {
            mark_response_disabled(&mut response);
        }
        let label = format!("Remove {name}");
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, &label));
        if enabled && response.hovered() {
            ui.painter()
                .rect_filled(target.shrink(2.0), Tokens::get(ui.ctx()).radius, c.bg_hover);
        }
        let ink = if !enabled {
            c.text_faint.gamma_multiply(0.5)
        } else if response.hovered() {
            c.text
        } else {
            c.text_dim
        };
        Icon::Close.paint(
            ui.painter(),
            Rect::from_center_size(target.center(), egui::Vec2::splat(REMOVE_ICON)),
            ink,
        );
        if let Some(reason) = kept
            && pressed_while_disabled(ui, &response)
        {
            refuse_press(ui.ctx(), reason);
        }
        let clicked = enabled && response.clicked();
        if enabled {
            response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(label);
        } else {
            response.on_disabled_hover_text(kept.unwrap_or_default());
        }
        clicked
    }

    /// What a right-click on a row offers.
    fn menu(&self, row: &Response, index: usize, count: usize) -> Option<OrderedListAction> {
        let offered = [
            (
                "Move up",
                "Alt+Up",
                (index == 0).then_some("It is the first."),
                (index > 0).then(|| moved(index, index - 1)),
            ),
            (
                "Move down",
                "Alt+Down",
                (index + 1 == count).then_some("It is the last."),
                (index + 1 < count).then(|| moved(index, index + 1)),
            ),
            (
                "Remove",
                "Del",
                self.kept(),
                self.kept()
                    .is_none()
                    .then_some(OrderedListAction::Edit(OrderedListEdit::Remove(index))),
            ),
        ];
        row_menu_popup(row)
            .show(|ui| {
                let mut taken = None;
                for (label, key, refusal, action) in offered {
                    let item = ui.add_enabled(
                        refusal.is_none(),
                        egui::Button::new(label).shortcut_text(key),
                    );
                    // The key is told as the item's shortcut, not as part of
                    // its name.
                    ui.ctx().accesskit_node_builder(item.id, |node| {
                        node.set_label(label);
                        node.set_keyboard_shortcut(key);
                    });
                    if item.menu_row_reason(refusal.unwrap_or_default()).clicked() {
                        taken = action;
                        ui.close();
                    }
                }
                taken
            })
            .and_then(|shown| shown.inner)
    }

    /// The button below the last row, and the names it offers.
    fn add_button(&self, ui: &mut Ui) -> Option<String> {
        let offered = self
            .addable
            .iter()
            .filter(|name| !holds(self.names, name))
            .collect::<Vec<_>>();
        let width = ui.available_width();
        let button = Button::new(&format!("+ {}", self.add))
            .accessible_label(self.add)
            .width(width)
            .menu()
            .unavailable(offered.is_empty().then_some(self.all_added))
            .show(ui);
        if offered.is_empty() {
            return None;
        }
        menu_popup(&button)
            .width(button.rect.width())
            .show(|ui| {
                let mut picked = None;
                menu_scroll_area(
                    offered.len() as f32 * MENU_ROW_HEIGHT,
                    ADDABLE_SHOWN * MENU_ROW_HEIGHT,
                )
                .show(ui, |ui| {
                    for name in offered {
                        let words = egui::RichText::new(name).font(theme::field_mono());
                        if ui.add(egui::Button::new(words)).clicked() {
                            picked = Some(name.clone());
                            ui.close();
                        }
                    }
                });
                picked
            })
            .and_then(|shown| shown.inner)
    }
}

/// The move of the name at `from` to the place `to`.
fn moved(from: usize, to: usize) -> OrderedListAction {
    OrderedListAction::Edit(OrderedListEdit::Move { from, to })
}

/// The face of the head's words.
fn head_font() -> egui::FontId {
    theme::sans(tokens::FS_0, FontWeight::Regular)
}

/// The face of a row's place.
fn place_font() -> egui::FontId {
    theme::mono(tokens::FS_0, FontWeight::Regular)
}

/// The faint line under a row.
fn rule(ui: &Ui, rect: Rect) {
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, Tokens::get(ui.ctx()).color.border.gamma_multiply(0.55)),
    );
}

#[cfg(test)]
mod tests;
