//! Column heads that are things a reader names: a head's menu on a secondary
//! press, the menu on a press where the head does not sort, and a head open
//! for entry, typed into and closed by Enter or Escape.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, vec2};

use super::*;
use crate::probe::{Geometry, pass};

const WIDTH: f32 = 900.0;
const HEIGHT: f32 = 300.0;
/// Where the corner columns stand among the page's columns.
const SLOW: usize = 2;
const FAST: usize = 3;

fn press(pos: Pos2, button: PointerButton) -> Vec<Event> {
    let edge = |pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), edge(true), edge(false)]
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

/// A corner table: a row name, its values, then two corners.
struct Corners {
    ctx: egui::Context,
    state: TableState,
    /// The head open for entry, and what has been typed into it.
    open: Option<(usize, String, bool)>,
}

impl Corners {
    fn new() -> Self {
        let ctx = egui::Context::default();
        crate::Theme::default().apply(&ctx);
        Self {
            ctx,
            state: TableState::default(),
            open: None,
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> (TableResponse, Geometry) {
        let columns = [
            Column::words("Row", 120.0).unsortable(),
            Column::name("Values", 200.0).unsortable(),
            Column::number("slow", 80.0).unsortable(),
            Column::number("fast", 80.0).unsortable(),
        ];
        let mut response = TableResponse::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, HEIGHT))),
            events,
            ..Default::default()
        };
        let open = &mut self.open;
        let state = &mut self.state;
        let (_, geometry) = pass(&self.ctx, input, |ui| {
            let editor = open.as_mut().map(|(column, text, focus)| HeadEditor {
                column: *column,
                text,
                focus: std::mem::take(focus),
            });
            response = DataTable::new("corners", &columns, 2)
                .state(state)
                .head_menus()
                .editing_head(editor)
                .show(ui, |row| {
                    vec![
                        Cell::text(format!("axis{row}")),
                        Cell::text("1, 2, 3"),
                        Cell::number("1"),
                        Cell::number("3"),
                    ]
                });
        });
        (response, geometry)
    }

    fn head(&mut self, column: usize) -> Rect {
        let (_, geometry) = self.frame(Vec::new());
        geometry
            .one(&format!("table.head.{column}"))
            .unwrap_or_else(|| panic!("head {column} is painted"))
    }
}

#[test]
fn a_secondary_press_on_a_head_asks_for_its_menu_where_the_pointer_is() {
    let mut table = Corners::new();
    let head = table.head(FAST);
    let (response, _) = table.frame(press(head.center(), PointerButton::Secondary));
    assert_eq!(response.head_menu, Some((FAST, head.center())));
    assert_eq!(response.context_menu, None, "no row's menu");
    assert_eq!(table.state.sort, None, "nothing is sorted");
}

#[test]
fn a_press_on_a_head_that_does_not_sort_asks_for_its_menu_under_it() {
    let mut table = Corners::new();
    let head = table.head(SLOW);
    let (response, _) = table.frame(press(head.center(), PointerButton::Primary));
    assert_eq!(response.head_menu, Some((SLOW, head.left_bottom())));
}

#[test]
fn an_open_head_takes_what_is_typed_and_closes_on_enter_or_escape() {
    let mut table = Corners::new();
    table.open = Some((SLOW, "slow".to_owned(), true));
    let _ = table.frame(Vec::new());
    // The head opens with its words selected, so what is typed replaces them.
    let (response, geometry) = table.frame(vec![Event::Text("slow_hot".to_owned())]);
    assert!(geometry.one("table.edit").is_some(), "the head is a field");
    assert_eq!(response.head_edited, None, "still open");
    assert_eq!(
        table.open.as_ref().map(|(_, text, _)| text.as_str()),
        Some("slow_hot"),
        "the typed words replace the head's"
    );
    let (response, _) = table.frame(vec![key(Key::Enter)]);
    assert_eq!(response.head_edited, Some(EditOutcome::Commit));

    table.open = Some((FAST, "fast".to_owned(), true));
    let _ = table.frame(Vec::new());
    let (response, _) = table.frame(vec![key(Key::Escape)]);
    assert_eq!(response.head_edited, Some(EditOutcome::Cancel));
}
