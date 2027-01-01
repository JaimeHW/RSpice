//! A context menu the keyboard opens too: Shift+F10 or the Menu key on the
//! widget that has the keyboard opens what a right click opens, as every
//! desktop toolkit does, so a plot's or a trace's menu needs no pointer.

use egui::containers::menu::MenuState;
use egui::{
    InnerResponse, Key, Modifiers, Popup, PopupCloseBehavior, Pos2, Response, SetOpenCommand, Ui,
};

/// Show `add_contents` as `response`'s context menu: opened by a right click
/// on it, or by Shift+F10 or the Menu key while it has the keyboard, then
/// beside it.
pub(crate) fn context_menu<R>(
    response: &Response,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    show(response, PopupCloseBehavior::CloseOnClick, add_contents)
}

/// [`context_menu`] for a menu with fields to type in: a click inside does
/// not close it, so each of its rows closes it itself.
pub(crate) fn context_menu_with_fields<R>(
    response: &Response,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    show(
        response,
        PopupCloseBehavior::CloseOnClickOutside,
        add_contents,
    )
}

/// [`context_menu`] for a row of a list that is a popup itself, drawn in `ui`.
///
/// egui keeps one popup open at a time, so a menu opened through it would
/// close the list it stands in, and itself with the list. This one keeps
/// whether it is open by itself. While it shows it is the list's open
/// submenu, so a press in it is not a press outside the list, which stays
/// open. Escape closes the menu and then the list.
pub(crate) fn context_menu_in_list<R>(
    ui: &Ui,
    response: &Response,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    let id = Popup::default_response_id(response);
    let place_id = id.with("open at");
    // Under the row, as every row's menu, so the name it acts on stays whole.
    let opened = if response.secondary_clicked() {
        response
            .interact_pointer_pos()
            .map(|pointer| Pos2::new(pointer.x, response.rect.bottom()))
    } else if asked_by_key(response) {
        Some(response.rect.left_bottom())
    } else {
        None
    };
    // egui lets go of the submenu once it or the list went a pass undrawn,
    // so a list opened again does not open with the menu it closed with.
    let place = opened.or_else(|| {
        row_menu_open(ui, id)
            .then(|| ui.data(|data| data.get_temp::<Pos2>(place_id)))
            .flatten()
    })?;
    let mut open =
        opened.is_some() || !ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
    let shown =
        rspice_ui_kit::widgets::menu_popup_at(id, ui.ctx().clone(), place, response.layer_id)
            .open_bool(&mut open)
            .close_behavior(PopupCloseBehavior::CloseOnClick)
            .show(add_contents);
    ui.data_mut(|data| {
        if open {
            data.insert_temp(place_id, place);
        } else {
            data.remove::<Pos2>(place_id);
        }
    });
    if shown.is_some() {
        MenuState::from_ui(ui, |list, _| list.open_item = Some(id));
    }
    shown
}

/// Whether the menu `id` of a row stands open over the list drawn in `ui`.
fn row_menu_open(ui: &Ui, id: egui::Id) -> bool {
    MenuState::from_ui(ui, |list, _| list.open_item == Some(id))
}

/// Whether any row's menu stands open over the list drawn in `ui`, which
/// then has the arrow keys.
pub(crate) fn any_row_menu_open(ui: &Ui) -> bool {
    MenuState::from_ui(ui, |list, _| list.open_item.is_some())
}

/// Whether the reader asked for the menu of `response`, which has the
/// keyboard, by Shift+F10 or the Menu key.
fn asked_by_key(response: &Response) -> bool {
    response.has_focus()
        && (response
            .ctx
            .input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::F10))
            || rspice_ui_kit::input::menu_key_pressed(&response.ctx))
}

fn show<R>(
    response: &Response,
    close_behavior: PopupCloseBehavior,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    let from_keys = asked_by_key(response);
    let id = Popup::default_response_id(response);
    let mut popup = rspice_ui_kit::widgets::context_menu_popup(response)
        .id(id)
        .close_behavior(close_behavior);
    if from_keys {
        popup = popup.open_memory(Some(SetOpenCommand::Bool(true)));
    }
    // A right click opens the menu at the pointer, which egui keeps from
    // the click on. Only a menu the keyboard opened has no such point and
    // stands beside the widget; the frame of the click has none stored yet
    // either, so the click itself must not count as one.
    if !response.secondary_clicked() && Popup::position_of_id(&response.ctx, id).is_none() {
        popup = popup.anchor(response);
    }
    popup.show(add_contents)
}

#[cfg(test)]
mod tests {
    use super::{context_menu, context_menu_in_list};
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// One frame of a button that opens a list of one row, whose menu holds
    /// one item: where the button, the row and the item stand, each while it
    /// is drawn, and whether the item was pressed.
    fn list_frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> ([Option<egui::Rect>; 3], bool) {
        let mut drawn = [None; 3];
        let mut pressed = false;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        let _ = ctx.run_headless(input, |ui| {
            let button = ui.button("+1");
            drawn[0] = Some(button.rect);
            rspice_ui_kit::widgets::menu_popup(&button)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    let row = ui.button("V(out)");
                    drawn[1] = Some(row.rect);
                    context_menu_in_list(ui, &row, |ui| {
                        let item = ui.button("Show only this");
                        drawn[2] = Some(item.rect);
                        pressed |= item.clicked();
                    });
                });
        });
        (drawn, pressed)
    }

    /// A press and release of `button` on `at`, as a mouse makes them: one
    /// frame each.
    fn press(
        ctx: &egui::Context,
        at: Option<egui::Rect>,
        button: egui::PointerButton,
    ) -> ([Option<egui::Rect>; 3], bool) {
        let pos = at.expect("it is drawn").center();
        let edge = |pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        list_frame(ctx, vec![egui::Event::PointerMoved(pos)]);
        list_frame(ctx, vec![edge(true)]);
        let (_, pressed) = list_frame(ctx, vec![edge(false)]);
        // A popup measures itself in the frame it opens in.
        (list_frame(ctx, Vec::new()).0, pressed)
    }

    /// A right click on a row of an open list opens the row's menu over the
    /// list. Taking its item closes the menu and leaves the list, and so does
    /// Escape, whose next press closes the list; the list opened again has no
    /// menu.
    #[test]
    fn a_row_of_a_list_has_a_menu_that_leaves_the_list_open() {
        use egui::PointerButton::{Primary, Secondary};
        let open = |drawn: [Option<egui::Rect>; 3]| drawn.map(|rect| rect.is_some());
        let ctx = egui::Context::default();
        let (closed, _) = list_frame(&ctx, Vec::new());
        let (list, _) = press(&ctx, closed[0], Primary);
        assert_eq!(open(list), [true, true, false]);

        let (menu, _) = press(&ctx, list[1], Secondary);
        assert_eq!(open(menu), [true, true, true]);
        let (after, pressed) = press(&ctx, menu[2], Primary);
        assert!(pressed, "the item takes the press");
        assert_eq!(open(after), [true, true, false]);

        let escape = || {
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        press(&ctx, list[1], Secondary);
        list_frame(&ctx, escape());
        let (after, _) = list_frame(&ctx, Vec::new());
        assert_eq!(open(after), [true, true, false]);
        list_frame(&ctx, escape());
        let (after, _) = list_frame(&ctx, Vec::new());
        assert_eq!(open(after), [true, false, false]);
        let (again, _) = press(&ctx, closed[0], Primary);
        assert_eq!(open(again), [true, true, false]);
    }

    /// A focused plot area and its menu, one frame: whether the menu drew.
    fn plot_frame(ctx: &egui::Context, focus: bool) -> bool {
        let mut shown = false;
        let _ = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let plot = ui.allocate_response(egui::vec2(400.0, 300.0), egui::Sense::click());
                if focus {
                    plot.request_focus();
                }
                shown = context_menu(&plot, |ui| ui.label("Autoscale")).is_some();
            },
        );
        shown
    }

    /// The Menu key on the focused plot opens the menu a right click opens,
    /// as Shift+F10 does; on a plot without the keyboard it opens nothing.
    #[test]
    fn the_menu_key_opens_a_focused_plots_menu() {
        let ctx = egui::Context::default();
        // The first frame lays the plot out; the second gives it the keyboard.
        plot_frame(&ctx, true);
        assert!(!plot_frame(&ctx, true), "nothing opened it yet");
        rspice_ui_kit::input::press_menu_key(&ctx);
        plot_frame(&ctx, true);
        assert!(
            plot_frame(&ctx, true),
            "the Menu key opened no menu on the focused plot"
        );

        let ctx = egui::Context::default();
        plot_frame(&ctx, false);
        rspice_ui_kit::input::press_menu_key(&ctx);
        plot_frame(&ctx, false);
        assert!(
            !plot_frame(&ctx, false),
            "the Menu key opened the menu of a plot without the keyboard"
        );
    }
}
