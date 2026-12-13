//! A page's actions at the end of its bar's controls: each on the bar while
//! the bar has room for it and every action before it, and the rest, from
//! the first that does not fit, rows of one menu a More button opens. Every
//! action stays one press away, labelled as it is on the bar, and none
//! stands under another control or past the bar's end.
//!
//! An action's width is the one it took when it last stood on the bar; one
//! not measured yet is laid out on the bar to be measured, and a pass whose
//! new measures change what fits is discarded and laid out again, so a bar
//! is never shown with an action over another.

use std::hash::Hash;

use egui::{Id, Response, Ui};

use crate::widgets::{
    Button, MenuRowReason, menu_button, menu_popup, pressed_while_disabled, refuse_press,
};

/// The button a bar's folded actions open from.
const MORE_LABEL: &str = "More";
/// What assistive technology calls it.
const MORE_ACCESSIBLE_LABEL: &str = "More actions";

/// Where a bar's action is drawn this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionPlace {
    /// On the bar, as a control.
    Bar,
    /// As a row of the menu the bar's More button opens.
    Menu,
}

/// The least room a bar's actions take: their More button alone, which
/// holds every one of them where nothing more fits.
pub fn bar_actions_least(ui: &Ui) -> f32 {
    Button::new(MORE_LABEL).menu().measured_width(ui)
}

/// Lay `actions` out after a bar's controls, each drawn by `show` where it
/// stands this frame: on the bar while there is room for it, otherwise as a
/// row of the More menu at the bar's end.
pub fn bar_actions<T: Copy>(
    ui: &mut Ui,
    id_salt: impl Hash + std::fmt::Debug,
    actions: &[T],
    mut show: impl FnMut(&mut Ui, T, ActionPlace),
) {
    let id = ui.id().with(id_salt);
    let width_id = |index: usize| id.with(("width", index));
    let widths: Vec<Option<f32>> = (0..actions.len())
        .map(|index| ui.ctx().data(|data| data.get_temp::<f32>(width_id(index))))
        .collect();
    let more = Button::new(MORE_LABEL)
        .menu()
        .accessible_label(MORE_ACCESSIBLE_LABEL);
    let (gap, room, more_width) = (
        ui.spacing().item_spacing.x,
        ui.available_width(),
        more.measured_width(ui),
    );
    let on_bar = fitting(&widths, gap, room, more_width);
    let mut measured = widths.clone();
    for (index, action) in actions.iter().take(on_bar).enumerate() {
        let drawn = ui
            .push_id(action_id(id, index), |ui| {
                show(ui, *action, ActionPlace::Bar)
            })
            .response
            .rect
            .width();
        if widths[index].is_none_or(|width| (width - drawn).abs() > 0.5) {
            ui.ctx()
                .data_mut(|data| data.insert_temp(width_id(index), drawn));
            measured[index] = Some(drawn);
        }
    }
    if on_bar < actions.len() {
        let button = ui.push_id(id.with("more"), |ui| more.show(ui)).inner;
        menu_popup(&button).show(|ui| {
            for (index, action) in actions.iter().enumerate().skip(on_bar) {
                ui.push_id(action_id(id, index), |ui| {
                    show(ui, *action, ActionPlace::Menu);
                });
            }
        });
    }
    // An action measured anew that changes what fits: the bar is laid out
    // again before it is shown, so none stands over another even once.
    if measured != widths && fitting(&measured, gap, room, more_width) != on_bar {
        ui.ctx()
            .request_discard("a bar's actions no longer fit as they were laid out");
    }
}

/// Each action's own id, wherever it stands, so its controls are its own
/// and not those of the action that stood in its place before.
fn action_id(bar: Id, index: usize) -> Id {
    bar.with(("action", index))
}

/// How many actions, the first first, stand on a bar with `room` for them,
/// `gap` apart, their widths as last measured: every one if all fit, or as
/// many as leave room for the More button, `more` wide, after them. An
/// action not measured yet takes no room, so it is laid out and measured.
fn fitting(widths: &[Option<f32>], gap: f32, room: f32, more: f32) -> usize {
    let width = |held: &Option<f32>| held.unwrap_or(0.0);
    let all = widths.iter().map(width).sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    if all <= room + 0.5 {
        return widths.len();
    }
    let mut used = more;
    widths
        .iter()
        .take_while(|held| {
            used += width(held) + gap;
            used <= room + 0.5
        })
        .count()
}

/// An action pressed to act: a button on the bar, a row of the More menu.
/// Greyed for `unavailable`'s reason, which a press on it hands to the
/// status bar.
pub fn bar_button(
    ui: &mut Ui,
    place: ActionPlace,
    label: &str,
    unavailable: Option<&str>,
) -> Response {
    match place {
        ActionPlace::Bar => Button::new(label).unavailable(unavailable).show(ui),
        ActionPlace::Menu => {
            let response = ui.add_enabled(unavailable.is_none(), egui::Button::new(label));
            refused_row(ui, response, unavailable)
        }
    }
}

/// An action that opens a menu of `contents`: a menu button on the bar that
/// opens it below, a row of the More menu that opens it beside. Greyed for
/// `unavailable`'s reason, it opens nothing.
pub fn bar_menu(
    ui: &mut Ui,
    place: ActionPlace,
    label: &str,
    unavailable: Option<&str>,
    contents: impl FnOnce(&mut Ui),
) -> Response {
    match place {
        ActionPlace::Bar => {
            let button = Button::new(label).menu().unavailable(unavailable).show(ui);
            if unavailable.is_none() {
                menu_popup(&button).show(contents);
            }
            button
        }
        ActionPlace::Menu => {
            let response = ui
                .add_enabled_ui(unavailable.is_none(), |ui| {
                    menu_button(ui, label, contents).response
                })
                .inner;
            refused_row(ui, response, unavailable)
        }
    }
}

/// A greyed row of the More menu says why beside the menu and, pressed, on
/// the status bar, as the greyed button on the bar does.
fn refused_row(ui: &Ui, response: Response, unavailable: Option<&str>) -> Response {
    let Some(reason) = unavailable else {
        return response;
    };
    if pressed_while_disabled(ui, &response) {
        refuse_press(ui.ctx(), reason);
    }
    response.menu_row_reason(reason)
}
