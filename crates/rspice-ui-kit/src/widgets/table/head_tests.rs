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
            Column::number("slow", 80.0).unsortable().menu(),
            Column::number("fast", 80.0).unsortable().menu(),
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

/// Heads that wrap: a head wider than its column takes a second line, and
/// the whole row of heads stands that tall; heads that fit keep one line,
/// as does a table that does not wrap its heads. A head too long for two
/// lines is cut short.
#[test]
fn a_head_wider_than_its_column_wraps_and_its_row_stands_two_lines_tall() {
    let ctx = egui::Context::default();
    crate::Theme::default().apply(&ctx);
    let head = |name: &str, wrap: bool| {
        // The last column takes the spare room, so the head's keeps its width.
        let columns = [
            Column::words("Trial", 120.0),
            Column::number(name, 90.0),
            Column::name("", 0.0).unsortable(),
        ];
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, HEIGHT))),
            ..Default::default()
        };
        let (output, geometry) = pass(&ctx, input, |ui| {
            let table = DataTable::new("wrapping", &columns, 1);
            let table = if wrap { table.wrap_heads() } else { table };
            let _ = table.show(ui, |_| {
                vec![Cell::text("1"), Cell::number("2.5"), Cell::empty()]
            });
        });
        let words = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some((
                    text.galley.text().to_owned(),
                    text.galley.rows.len(),
                    text.galley.elided,
                )),
                _ => None,
            })
            .collect::<Vec<_>>();
        let rect = geometry.one("table.head").expect("a head");
        (rect.height(), words)
    };
    let (one, _) = head("gain", true);
    assert_eq!(head("gain", false).0, one, "heads that fit keep one line");
    let (two, words) = head("power-down leakage", true);
    assert!(
        two > one + 8.0,
        "a wrapped head's row is two lines tall: {one} then {two}"
    );
    assert!(
        words.contains(&("power-down leakage".to_owned(), 2, false)),
        "the head is whole over its two lines: {words:?}"
    );
    assert_eq!(
        head("power-down leakage", false).0,
        one,
        "unless the table wraps none"
    );
    let (_, words) = head(
        "power-down leakage at the lowest supply and the hottest corner",
        true,
    );
    assert!(
        words.iter().any(|(_, rows, cut)| *rows == 2 && *cut),
        "a head too long for two lines is cut short: {words:?}"
    );
}
