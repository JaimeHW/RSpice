//! A menu's height against its rows.

use egui::{Context, Id, LayerId, Pos2, RawInput, Rect, pos2, vec2};

use super::*;

const SCREEN: Rect = Rect::from_min_max(Pos2::ZERO, pos2(800.0, 900.0));
const POPUP: &str = "menu-test";

fn context() -> Context {
    let ctx = Context::default();
    crate::Theme::default().apply(&ctx);
    ctx
}

/// One frame of an open menu of `rows` rows, each the kit's menu row
/// height, standing in [`menu_scroll_area`] with `room` for them.
fn menu_frame(ctx: &Context, rows: usize, room: f32) {
    let row = MENU_ROW_HEIGHT;
    let input = RawInput {
        screen_rect: Some(SCREEN),
        ..Default::default()
    };
    let _ = ctx.run_ui(input, |ui| {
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
