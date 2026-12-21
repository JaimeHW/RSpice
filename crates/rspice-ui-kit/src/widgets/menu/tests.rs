//! A menu's height against its rows, and its keyboard.

use crate::raster::HeadlessContext as _;
use egui::{
    CentralPanel, Context, Event, Id, Key, LayerId, Modifiers, Pos2, RawInput, Rect, Ui, pos2, vec2,
};

use super::*;

const SCREEN: Rect = Rect::from_min_max(Pos2::ZERO, pos2(800.0, 900.0));
const POPUP: &str = "menu-test";

fn context() -> Context {
    let ctx = Context::default();
    crate::Theme::default().apply(&ctx);
    ctx
}

fn key(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// One frame of an open menu of `rows` rows, each the kit's menu row
/// height, standing in [`menu_scroll_area`] with `room` for them.
fn menu_frame(ctx: &Context, rows: usize, room: f32) {
    let row = MENU_ROW_HEIGHT;
    let input = RawInput {
        screen_rect: Some(SCREEN),
        ..Default::default()
    };
    let _ = ctx.run_headless(input, |ui| {
        menu_popup_at(
            Id::new(POPUP),
            ui.ctx().clone(),
            pos2(100.0, 40.0),
            LayerId::background(),
        )
        .open(true)
        .show(|ui| {
            menu_scroll_area(rows as f32 * row, room).show(ui, |ui| {
                for _ in 0..rows {
                    let _ = ui.allocate_exact_size(vec2(ui.available_width(), row), Sense::click());
                }
            });
        });
    });
}

/// The height of the menu's surface, its frame and border included.
fn menu_height(ctx: &Context) -> f32 {
    ctx.memory(|memory| memory.area_rect(Id::new(POPUP)))
        .expect("the menu is shown")
        .height()
}

#[test]
fn a_menu_is_as_tall_as_its_rows_and_scrolls_only_past_the_room_it_has() {
    let ctx = context();
    let row = MENU_ROW_HEIGHT;
    // A short menu first, in the same place, as a wire's menu before an
    // instance's: egui keeps the height a popup took.
    for _ in 0..3 {
        menu_frame(&ctx, 4, 800.0);
    }
    let short = menu_height(&ctx);
    assert!(short < 6.0 * row, "four rows stand in {short}");
    let frame = short - 4.0 * row;
    for _ in 0..3 {
        menu_frame(&ctx, 20, 800.0);
    }
    assert!(
        (menu_height(&ctx) - (20.0 * row + frame)).abs() < 1.0,
        "twenty rows after four stand in {}, not {}",
        menu_height(&ctx),
        20.0 * row + frame
    );
    // Taller than egui's first 400 pt from the first frame.
    let fresh = context();
    for _ in 0..3 {
        menu_frame(&fresh, 24, 800.0);
    }
    assert!(
        (menu_height(&fresh) - (24.0 * row + frame)).abs() < 1.0,
        "twenty-four rows stand in {}",
        menu_height(&fresh)
    );
    // Rows taller than the room scroll in it.
    for _ in 0..3 {
        menu_frame(&ctx, 50, 300.0);
    }
    assert!(
        (menu_height(&ctx) - (300.0 + frame)).abs() < 1.0,
        "fifty rows in 300 pt of room stand in {}",
        menu_height(&ctx)
    );
}

/// A frame of a menu, open while `open`, of a row and a greyed row that says
/// why it is greyed; returns both rows' rectangles.
fn greyed_frame(ctx: &Context, events: Vec<Event>, open: &mut bool) -> (Rect, Rect) {
    let mut rows = (Rect::NOTHING, Rect::NOTHING);
    let input = RawInput {
        screen_rect: Some(SCREEN),
        events,
        ..Default::default()
    };
    let _ = ctx.run_headless(input, |ui| {
        CentralPanel::default().show(ui, |ui| {
            if *open {
                menu_popup_at(
                    Id::new(POPUP),
                    ui.ctx().clone(),
                    pos2(100.0, 40.0),
                    ui.layer_id(),
                )
                .open_bool(open)
                .show(|ui: &mut Ui| {
                    rows.0 = ui.button("Plot").rect;
                    rows.1 = ui
                        .add_enabled(false, egui::Button::new("Delete"))
                        .menu_row_reason("Nothing is selected.")
                        .rect;
                });
            }
        });
    });
    rows
}

/// A press and release of the primary button at `at`.
fn tap(at: Pos2) -> [Vec<Event>; 2] {
    let button = |pressed| Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    [
        vec![Event::PointerMoved(at), button(true)],
        vec![button(false)],
    ]
}

#[test]
fn a_press_on_a_greyed_row_leaves_its_menu_open_and_a_press_on_a_row_closes_it() {
    let ctx = context();
    let mut open = true;
    let (plot, delete) = greyed_frame(&ctx, Vec::new(), &mut open);
    for events in tap(delete.center()) {
        let _ = greyed_frame(&ctx, events, &mut open);
    }
    assert!(open, "a press on the greyed row closed its menu");
    for _ in 0..2 {
        let _ = greyed_frame(&ctx, Vec::new(), &mut open);
    }
    for events in tap(plot.center()) {
        let _ = greyed_frame(&ctx, events, &mut open);
    }
    assert!(!open, "a press on a row leaves its menu open");
}

/// A frame of a field that holds the keyboard and, while `open`, a menu of
/// three buttons over it; returns the button pressed and the field.
fn keyed_frame(ctx: &Context, events: Vec<Event>, open: &mut bool) -> (Option<usize>, Response) {
    let mut pressed = None;
    let mut field = None;
    let input = RawInput {
        screen_rect: Some(SCREEN),
        events,
        ..Default::default()
    };
    let _ = ctx.run_headless(input, |ui| {
        CentralPanel::default().show(ui, |ui| {
            let response = ui.add(egui::Button::new("Field"));
            if *open {
                menu_popup_at(
                    Id::new(POPUP),
                    ui.ctx().clone(),
                    response.rect.right_bottom(),
                    ui.layer_id(),
                )
                .open_bool(open)
                .show(|ui: &mut Ui| {
                    for (index, label) in ["Plot", "Copy", "Delete"].into_iter().enumerate() {
                        if ui.button(label).clicked() {
                            pressed = Some(index);
                        }
                    }
                });
            }
            field = Some(response);
        });
    });
    (pressed, field.expect("the field is drawn"))
}

#[test]
fn the_arrows_walk_an_open_menu_and_its_close_gives_the_keyboard_back() {
    let ctx = context();
    let mut open = false;
    let (_, field) = keyed_frame(&ctx, Vec::new(), &mut open);
    ctx.memory_mut(|memory| memory.request_focus(field.id));
    let _ = keyed_frame(&ctx, Vec::new(), &mut open);

    open = true;
    let _ = keyed_frame(&ctx, Vec::new(), &mut open);
    let _ = keyed_frame(&ctx, vec![key(Key::ArrowDown)], &mut open);
    let _ = keyed_frame(&ctx, vec![key(Key::ArrowDown)], &mut open);
    let focused = ctx.memory(|memory| memory.focused());
    assert_ne!(focused, Some(field.id), "the menu took the keyboard");
    let (pressed, _) = keyed_frame(&ctx, vec![key(Key::Enter)], &mut open);
    assert_eq!(pressed, Some(1), "Enter presses the second row, Copy");

    let _ = keyed_frame(&ctx, vec![key(Key::End)], &mut open);
    let _ = keyed_frame(&ctx, vec![key(Key::ArrowDown)], &mut open);
    let (pressed, _) = keyed_frame(&ctx, vec![key(Key::Space)], &mut open);
    assert_eq!(
        pressed,
        Some(0),
        "Down from the last row wraps to the first"
    );

    let _ = keyed_frame(&ctx, vec![key(Key::Escape)], &mut open);
    assert!(!open, "Escape closes the menu");
    for _ in 0..3 {
        let _ = keyed_frame(&ctx, Vec::new(), &mut open);
    }
    assert_eq!(
        ctx.memory(|memory| memory.focused()),
        Some(field.id),
        "the field the menu took the keyboard from has it back"
    );
}
