//! A page bar's controls, actions and end against the widths it is laid out
//! at.

use crate::raster::HeadlessContext as _;
use std::cell::RefCell;

use egui::{
    CentralPanel, Context, Event, Frame, LayerId, Modifiers, PointerButton, Pos2, RawInput, Rect,
    vec2,
};

use super::*;
use crate::widgets::Button;

/// A run set's actions, as long as the Corners & sweeps bar's.
const ACTIONS: [&str; 7] = [
    "Add row",
    "Add corner",
    "Row",
    "Corner",
    "Every combination",
    "Import\u{2026}",
    "Export\u{2026}",
];

fn context() -> Context {
    let ctx = Context::default();
    crate::Theme::default().apply(&ctx);
    ctx
}

/// Where each action stood in the last pass of a frame.
type Placed = Vec<(&'static str, ActionPlace)>;

/// One frame of a bar `width` wide: a control the bar always keeps, the
/// actions after it, and a button at the end.
fn frame(ctx: &Context, width: f32, events: Vec<Event>) -> Placed {
    let placed = RefCell::new(Placed::new());
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 400.0))),
        events,
        ..Default::default()
    };
    let _ = ctx.run_headless(input, |ui| {
        placed.borrow_mut().clear();
        CentralPanel::default().frame(Frame::NONE).show(ui, |ui| {
            PageBar::new().show_with_end(
                ui,
                |ui| {
                    let _ = Button::new("Default plan \u{b7} top \u{b7} schematic").show(ui);
                    bar_actions(ui, "actions", &ACTIONS, |ui, label, place| {
                        placed.borrow_mut().push((label, place));
                        let _ = bar_button(ui, place, label, None);
                    });
                },
                |ui| {
                    let _ = Button::new("Open Run 1").show(ui);
                },
            );
        });
    });
    placed.into_inner()
}

/// Every control the last frame drew on the bar, left to right.
fn controls(ctx: &Context) -> Vec<Rect> {
    let mut rects: Vec<Rect> = ctx.viewport(|viewport| {
        viewport
            .prev_pass
            .widgets
            .get_layer(LayerId::background())
            .filter(|widget| widget.sense.senses_click())
            .map(|widget| widget.rect)
            .collect()
    });
    rects.sort_by(|a, b| a.left().total_cmp(&b.left()));
    rects
}

/// Lay the bar out at `width` until it settles, then check that no control
/// stands over another or past the bar's ends, and that every action is on
/// the bar or behind its More button. Returns how many stand on the bar.
fn settled(ctx: &Context, width: f32) -> usize {
    let mut placed = Placed::new();
    for _ in 0..3 {
        placed = frame(ctx, width, Vec::new());
    }
    let rects = controls(ctx);
    for (index, a) in rects.iter().enumerate() {
        assert!(
            a.left() >= PANEL_INSET - 0.5 && a.right() <= width - PANEL_INSET + 0.5,
            "at {width} a control at {a:?} stands past the bar's end"
        );
        for b in &rects[index + 1..] {
            assert!(
                !a.shrink(0.5).intersects(b.shrink(0.5)),
                "at {width} the controls at {a:?} and {b:?} overlap"
            );
        }
    }
    let on_bar = placed
        .iter()
        .filter(|(_, place)| *place == ActionPlace::Bar)
        .count();
    let labels: Vec<&str> = placed.iter().map(|(label, _)| *label).collect();
    assert_eq!(
        labels,
        ACTIONS[..on_bar],
        "at {width} the actions on the bar are the first ones, in order"
    );
    let more = usize::from(on_bar < ACTIONS.len());
    assert_eq!(
        rects.len(),
        1 + on_bar + more + 1,
        "at {width} the bar holds its control, {on_bar} actions, {more} More button and its end"
    );
    on_bar
}

#[test]
fn a_bar_folds_the_actions_it_has_no_room_for_and_nothing_overlaps_at_any_width() {
    let ctx = context();
    let widths = [560.0, 720.0, 900.0, 1100.0, 1400.0, 2000.0];
    let mut on_bar = Vec::new();
    // Widening from the narrowest, then narrowing again from the widest:
    // an action folded since the bar was first laid out keeps the width it
    // was measured at, and one that unfolds is measured again.
    for width in widths.iter().chain(widths.iter().rev()) {
        on_bar.push(settled(&ctx, *width));
    }
    assert!(
        on_bar[0] < ACTIONS.len(),
        "the narrowest bar folds some actions"
    );
    assert_eq!(
        on_bar[widths.len() - 1],
        ACTIONS.len(),
        "the widest bar holds every action"
    );
    assert!(
        on_bar[..widths.len()].is_sorted(),
        "a wider bar holds no fewer actions: {on_bar:?}"
    );
    assert_eq!(
        on_bar[..widths.len()],
        on_bar[widths.len()..]
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>(),
        "narrowing again folds as widening unfolded"
    );
}

#[test]
fn the_folded_actions_are_rows_of_the_more_menu_in_their_order() {
    let ctx = context();
    let width = 720.0;
    let on_bar = settled(&ctx, width);
    assert!(on_bar < ACTIONS.len(), "the bar folds some actions");
    let more = controls(&ctx)[1 + on_bar].center();
    let press = |pressed| Event::PointerButton {
        pos: more,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let _ = frame(&ctx, width, vec![Event::PointerMoved(more)]);
    let _ = frame(&ctx, width, vec![press(true)]);
    let _ = frame(&ctx, width, vec![press(false)]);
    let placed = frame(&ctx, width, Vec::new());
    let expected: Placed = ACTIONS
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let place = if index < on_bar {
                ActionPlace::Bar
            } else {
                ActionPlace::Menu
            };
            (*label, place)
        })
        .collect();
    assert_eq!(
        placed, expected,
        "every action is on the bar or a row of the open More menu"
    );
}

/// A fact given in forms stands whole in the first that fits, or not at
/// all; any other report cut short is cut at a word, so a figure is never
/// cut and "1 of 48" never reads "1 of 4".
#[test]
fn a_fact_stands_whole_or_not_at_all_and_no_report_is_cut_inside_a_figure() {
    let ctx = context();
    let _ = ctx.run_headless(RawInput::default(), |ui| {
        let font = report_font();
        let width = |words: &str| {
            ui.painter()
                .layout_no_wrap(words.to_owned(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
        };
        let long = "1 of 48 driven differently";
        let short = "1 of 48 differ";
        let shorter = [short.to_owned()];
        assert_eq!(
            whole_form(ui, long, &shorter, &font, width(long)),
            Some(long)
        );
        assert_eq!(
            whole_form(ui, long, &shorter, &font, width(long) - 1.0),
            Some(short)
        );
        assert_eq!(
            whole_form(ui, long, &shorter, &font, width(short) - 1.0),
            None
        );
        assert_eq!(
            fitted_report(ui, long, &font, width("1 of 48")),
            "1 of\u{2026}"
        );
    });
}
