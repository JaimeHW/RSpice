//! The shared table's behaviour, measured: what it selects, sorts, folds and
//! filters, how the keyboard moves it, and where its heads, spans and cells
//! land as it scrolls. Geometry comes from the probes the table publishes in
//! test builds, never from pixels.

use std::cell::Cell as Counter;
use std::collections::BTreeSet;

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, vec2};

use super::geometry::Columns;
use super::state::{Line, Step, arrange, step};
use super::*;
use crate::probe::{Geometry as PageGeometry, pass as page_pass};

const WIDTH: f32 = 1100.0;
const HEIGHT: f32 = 720.0;

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    crate::Theme::default().apply(&ctx);
    ctx
}

fn key(key: Key) -> Event {
    key_with(key, Modifiers::NONE)
}

fn key_with(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn press(pos: Pos2, button: PointerButton) -> Vec<Event> {
    let edge = |pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), edge(true), edge(false)]
}

fn click(pos: Pos2) -> Vec<Event> {
    press(pos, PointerButton::Primary)
}

/// One frame of whatever `draw` lays out, at `width`, over `events`.
fn frame(
    ctx: &egui::Context,
    width: f32,
    events: Vec<Event>,
    mut draw: impl FnMut(&mut egui::Ui) -> TableResponse,
) -> (TableResponse, PageGeometry, egui::FullOutput) {
    let mut response = TableResponse::default();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, HEIGHT))),
        events,
        ..Default::default()
    };
    let (output, geometry) = page_pass(ctx, input, |ui| response = draw(ui));
    (response, geometry, output)
}

fn named_columns() -> Vec<Column> {
    vec![
        Column::name("Output", 160.0),
        Column::number("Value", 96.0),
        Column::words("Pass/fail", 70.0),
    ]
}

/// "Row n", its value n, and a failure on every third row.
fn named_row(row: usize) -> Vec<Cell> {
    vec![
        Cell::text(format!("Row {row}")),
        Cell::number(format!("{row}.0")).sort_by(SortKey::Number(row as f64)),
        if row.is_multiple_of(3) {
            Cell::text("Fail").toned(Tone::Error)
        } else {
            Cell::text("Pass").toned(Tone::Neutral)
        },
    ]
}

fn keys_for(rows: usize) -> Vec<RowKey> {
    (0..rows)
        .map(|row| RowKey::from(format!("r{row}")))
        .collect()
}

/// The rows a frame showed, by their index in the page's order, top first.
fn shown(geometry: &PageGeometry, rows: usize) -> Vec<usize> {
    let mut lines = (0..rows)
        .filter_map(|row| Some((geometry.one(&format!("table.line.{row}"))?.top(), row)))
        .collect::<Vec<_>>();
    lines.sort_by(|left, right| left.0.total_cmp(&right.0));
    lines.into_iter().map(|(_, row)| row).collect()
}

fn head(geometry: &PageGeometry, column: usize) -> Rect {
    geometry
        .one(&format!("table.head.{column}"))
        .unwrap_or_else(|| panic!("column {column}'s head is painted"))
}

fn cell(geometry: &PageGeometry, column: usize) -> Rect {
    geometry
        .one(&format!("table.cell.{column}"))
        .unwrap_or_else(|| panic!("column {column} is painted"))
}

/// A table of the named rows with state, keyed, clicked open on `row`.
struct Keyed {
    ctx: egui::Context,
    columns: Vec<Column>,
    keys: Vec<RowKey>,
    rows: usize,
    state: TableState,
    max_height: f32,
}

impl Keyed {
    fn new(rows: usize) -> Self {
        Self {
            ctx: context(),
            columns: named_columns(),
            keys: keys_for(rows),
            rows,
            state: TableState::default(),
            max_height: f32::INFINITY,
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> (TableResponse, PageGeometry) {
        let Self {
            ctx,
            columns,
            keys,
            rows,
            state,
            max_height,
        } = self;
        let (response, geometry, _) = frame(ctx, WIDTH, events, |ui| {
            DataTable::new("keyed", columns, *rows)
                .state(state)
                .keys(keys)
                .max_height(*max_height)
                .show(ui, named_row)
        });
        (response, geometry)
    }

    /// Click row `row`'s first cell, which the table answers by selecting it
    /// and taking the keyboard.
    fn click_row(&mut self, row: usize) -> TableResponse {
        let (_, geometry) = self.frame(Vec::new());
        let line = geometry
            .one(&format!("table.line.{row}"))
            .expect("the row is in view");
        let (response, _) = self.frame(click(line.left_center() + vec2(20.0, 0.0)));
        let _ = self.frame(Vec::new());
        response
    }

    fn keys(&mut self, pressed: Key) -> (TableResponse, PageGeometry) {
        self.frame(vec![key(pressed)])
    }
}

#[test]
fn a_click_selects_the_row_by_index_and_key() {
    let mut table = Keyed::new(6);
    let response = table.click_row(2);
    assert!(response.selection_changed);
    assert_eq!(response.clicked, Some(2));
    assert_eq!(table.state.selected_row(), Some(2));
    assert_eq!(table.state.selected_key(), Some(&RowKey::from("r2")));
    let (_, geometry) = table.frame(Vec::new());
    assert_eq!(
        geometry.one("table.selected"),
        geometry.one("table.line.2"),
        "the selected row carries the wash"
    );
}

#[test]
fn the_arrow_keys_act_only_once_the_table_has_the_keyboard() {
    let mut table = Keyed::new(6);
    table.state.select(1, Some(RowKey::from("r1")));
    let (response, _) = table.keys(Key::ArrowDown);
    assert!(!response.selection_changed);
    assert_eq!(
        table.state.selected_row(),
        Some(1),
        "an unfocused table ignores keys"
    );

    let _ = table.click_row(1);
    let (response, _) = table.keys(Key::ArrowDown);
    assert!(response.selection_changed);
    assert_eq!(table.state.selected_row(), Some(2));
    assert_eq!(table.state.selected_key(), Some(&RowKey::from("r2")));
    let _ = table.keys(Key::ArrowUp);
    let _ = table.keys(Key::ArrowUp);
    let _ = table.keys(Key::ArrowUp);
    assert_eq!(
        table.state.selected_row(),
        Some(0),
        "Up stops at the first row"
    );
    let _ = table.keys(Key::ArrowDown);
    assert_eq!(
        table.state.selected_row(),
        Some(1),
        "the table kept the keyboard"
    );
}

#[test]
fn home_end_and_the_page_keys_move_by_the_page_and_bring_the_row_into_view() {
    let mut table = Keyed::new(100);
    // A head and ten rows.
    table.max_height = TABLE_HEAD_H + 10.0 * TABLE_ROW_H;
    let _ = table.click_row(0);

    let (_, geometry) = table.keys(Key::End);
    assert_eq!(table.state.selected_row(), Some(99));
    let head = geometry.one("table.head").expect("head");
    let body = head.bottom()..=head.bottom() + 10.0 * TABLE_ROW_H + 0.5;
    let selected = geometry
        .one("table.selected")
        .expect("the last row is in view");
    assert!(
        body.contains(&selected.top()) && body.contains(&selected.bottom()),
        "the last row shows whole: {selected:?} in {body:?}"
    );

    let _ = table.keys(Key::Home);
    assert_eq!(table.state.selected_row(), Some(0));
    let _ = table.keys(Key::PageDown);
    assert_eq!(
        table.state.selected_row(),
        Some(10),
        "a page is the rows in view"
    );
    let (_, geometry) = table.keys(Key::PageDown);
    assert_eq!(table.state.selected_row(), Some(20));
    let selected = geometry.one("table.selected").expect("row 20 is in view");
    assert!(selected.bottom() <= head.bottom() + 10.0 * TABLE_ROW_H + 0.5);
    let _ = table.keys(Key::PageUp);
    assert_eq!(table.state.selected_row(), Some(10));
}

/// A table whose second and third columns open for entry.
fn editable_row(row: usize) -> Vec<Cell> {
    vec![
        Cell::text(format!("Row {row}")),
        Cell::number("1.0").editable(),
        Cell::number("2.0").editable(),
    ]
}

#[test]
fn enter_or_f2_open_a_cell_tab_moves_on_and_escape_leaves_it() {
    let ctx = context();
    let columns = named_columns();
    let mut state = TableState::default();
    let mut text = String::from("1.0");
    let draw =
        |state: &mut TableState, open: Option<(usize, usize, bool)>, text: &mut String, events| {
            frame(&ctx, WIDTH, events, |ui| {
                DataTable::new("edit", &columns, 4)
                    .state(state)
                    .editing(open.map(|(row, column, focus)| CellEditor {
                        row,
                        column,
                        text: &mut *text,
                        focus,
                    }))
                    .show(ui, editable_row)
            })
            .0
        };
    let geometry = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("edit", &columns, 4)
            .state(&mut state)
            .show(ui, editable_row)
    })
    .1;
    let name = cell(&geometry, 0);
    let row_one = geometry.one("table.line.1").expect("row 1");
    let _ = draw(
        &mut state,
        None,
        &mut text,
        click(Pos2::new(name.center().x, row_one.center().y)),
    );
    let _ = draw(&mut state, None, &mut text, Vec::new());
    assert_eq!(state.selected_row(), Some(1));

    let response = draw(&mut state, None, &mut text, vec![key(Key::Enter)]);
    assert_eq!(
        response.edit,
        Some((1, 1)),
        "Enter opens the first editable cell"
    );
    let opened = response
        .edit_rect
        .expect("the open cell's place is reported");
    let column = head(&geometry, 1);
    assert!(
        (opened.left() - column.left()).abs() < 0.5
            && (opened.right() - column.right()).abs() < 0.5,
        "the open cell spans its column: {opened:?} under {column:?}"
    );
    assert!(
        (opened.top() - row_one.top()).abs() < 0.5
            && (opened.bottom() - row_one.bottom()).abs() < 0.5,
        "and its row: {opened:?} on {row_one:?}"
    );
    let response = draw(&mut state, None, &mut text, vec![key(Key::F2)]);
    assert_eq!(response.edit, Some((1, 1)), "so does F2");

    let _ = draw(&mut state, Some((1, 1, true)), &mut text, Vec::new());
    let response = draw(
        &mut state,
        Some((1, 1, false)),
        &mut text,
        vec![key(Key::Tab)],
    );
    assert_eq!(response.edited, Some(EditOutcome::Commit), "Tab commits");
    assert_eq!(
        response.edit,
        Some((1, 2)),
        "and opens the next editable cell"
    );

    let _ = draw(&mut state, Some((1, 2, true)), &mut text, Vec::new());
    let response = draw(
        &mut state,
        Some((1, 2, false)),
        &mut text,
        vec![key(Key::Escape)],
    );
    assert_eq!(
        response.edited,
        Some(EditOutcome::Cancel),
        "Escape leaves it"
    );
    assert_eq!(response.edit, None);
    let _ = draw(&mut state, None, &mut text, Vec::new());
    let _ = draw(&mut state, None, &mut text, vec![key(Key::ArrowDown)]);
    assert_eq!(
        state.selected_row(),
        Some(2),
        "the closed cell handed the keyboard back to the table"
    );
}

#[test]
fn a_clicked_cell_shows_no_box_and_the_arrows_ring_the_cursor_in_grey() {
    let ctx = context();
    let columns = named_columns();
    let mut state = TableState::default();
    let draw = |state: &mut TableState, events| {
        frame(&ctx, WIDTH, events, |ui| {
            DataTable::new("cursor", &columns, 4)
                .state(state)
                .cell_selection()
                .show(ui, editable_row)
        })
    };
    let (_, geometry, _) = draw(&mut state, Vec::new());
    let value = cell(&geometry, 1);
    let row_one = geometry.one("table.line.1").expect("row 1");
    let _ = draw(
        &mut state,
        click(Pos2::new(value.center().x, row_one.center().y)),
    );
    let _ = draw(&mut state, vec![Event::PointerGone]);
    let (_, geometry, _) = draw(&mut state, Vec::new());
    assert_eq!(
        (state.selected_row(), state.selected_column()),
        (Some(1), Some(1)),
        "the click put the cursor on the cell"
    );
    assert_eq!(
        geometry.one("table.cell_box"),
        None,
        "a click draws no box round the cell"
    );
    assert_eq!(geometry.all("focus.ring"), Vec::new());

    let (_, geometry, output) = draw(&mut state, vec![key(Key::ArrowRight)]);
    assert_eq!(state.selected_column(), Some(2), "Right moved the cursor");
    let cursor = geometry
        .one("table.cell_box")
        .expect("the arrows show the cursor");
    let ring = geometry.one("focus.ring").expect("drawn as the focus ring");
    assert!(cursor.contains_rect(ring));
    let stroke = crate::theme::focus_ring_stroke(&crate::tokens::Tokens::get(&ctx));
    assert!(
        output.shapes.iter().any(|clipped| matches!(
            &clipped.shape,
            egui::Shape::Rect(shape) if shape.rect == ring && shape.stroke == stroke
        )),
        "the cursor is ringed in the neutral focus stroke"
    );

    let _ = draw(
        &mut state,
        click(Pos2::new(value.center().x, row_one.center().y)),
    );
    let (_, geometry, _) = draw(&mut state, vec![Event::PointerGone]);
    assert_eq!(
        geometry.one("table.cell_box"),
        None,
        "a press hides the cursor again"
    );
}

/// A tap on another cell closes the open one and names the next. The page
/// takes the closed one with what was typed in it before it opens the next.
#[test]
fn a_tap_on_another_cell_hands_over_the_closed_one_before_the_next_opens() {
    let ctx = context();
    let columns = named_columns();
    let mut state = TableState::default();
    let mut open = Some((1, String::from("typed")));
    let mut focus = true;
    let mut draw = |open: &mut Option<(usize, String)>, events| {
        let focus = std::mem::take(&mut focus);
        frame(&ctx, WIDTH, events, |ui| {
            DataTable::new("tap", &columns, 4)
                .state(&mut state)
                .editing(open.as_mut().map(|(row, text)| CellEditor {
                    row: *row,
                    column: 1,
                    text,
                    focus,
                }))
                .show(ui, editable_row)
        })
    };
    let _ = draw(&mut open, Vec::new());
    let (_, geometry, _) = draw(&mut open, Vec::new());
    let value = cell(&geometry, 1);
    let row_three = geometry.one("table.line.3").expect("row 3");
    let at = Pos2::new(value.center().x, row_three.center().y);
    let mut answered = Vec::new();
    for events in [click(at), Vec::new(), Vec::new()] {
        let (response, _, _) = draw(&mut open, events);
        if let Some((closed, outcome)) = response.take_closed(&mut open) {
            answered.push(format!("{} {outcome:?}", closed.1));
        }
        if let Some((row, _)) = response.edit {
            answered.push(format!("row {row}"));
            open = Some((row, String::new()));
        }
    }
    assert_eq!(answered, ["typed Left", "row 3"]);
    assert_eq!(open, Some((3, String::new())), "the next cell stays open");
}

#[test]
fn a_cell_closed_by_a_click_elsewhere_reports_it_was_left_and_enter_commits() {
    let ctx = context();
    let columns = named_columns();
    let mut state = TableState::default();
    let mut text = String::from("1.0");
    let draw = |state: &mut TableState, focus: bool, text: &mut String, events| {
        frame(&ctx, WIDTH, events, |ui| {
            DataTable::new("leave", &columns, 4)
                .state(state)
                .editing(Some(CellEditor {
                    row: 1,
                    column: 1,
                    text: &mut *text,
                    focus,
                }))
                .show(ui, editable_row)
        })
    };
    let (_, geometry, _) = draw(&mut state, true, &mut text, Vec::new());
    let name = cell(&geometry, 0);
    let row_three = geometry.one("table.line.3").expect("row 3");
    let _ = draw(&mut state, false, &mut text, Vec::new());
    let edited = [
        click(Pos2::new(name.center().x, row_three.center().y)),
        Vec::new(),
    ]
    .into_iter()
    .find_map(|events| draw(&mut state, false, &mut text, events).0.edited);
    assert_eq!(
        edited,
        Some(EditOutcome::Left),
        "a click elsewhere leaves the cell"
    );

    let _ = draw(&mut state, true, &mut text, Vec::new());
    let (response, _, _) = draw(&mut state, false, &mut text, vec![key(Key::Enter)]);
    assert_eq!(
        response.edited,
        Some(EditOutcome::Commit),
        "Enter commits it"
    );
}

/// A cell being typed in keeps its field, its words and the keyboard while
/// its row is scrolled out of view, and leaving it then reports it was left.
#[test]
fn a_cell_scrolled_out_of_view_keeps_what_is_typed_in_it() {
    const ROWS: usize = 200;
    let ctx = context();
    let columns = named_columns();
    let mut state = TableState::default();
    let mut text = String::from("1.0");
    let draw = |state: &mut TableState, focus: bool, text: &mut String, events| {
        frame(&ctx, WIDTH, events, |ui| {
            DataTable::new("scrolled", &columns, ROWS)
                .state(state)
                .editing(Some(CellEditor {
                    row: 1,
                    column: 1,
                    text: &mut *text,
                    focus,
                }))
                .show(ui, editable_row)
        })
    };
    let (_, geometry, _) = draw(&mut state, true, &mut text, Vec::new());
    let height = geometry.one("table.line.1").expect("the open row").top();
    let over = Pos2::new(cell(&geometry, 0).center().x, height);
    let _ = draw(
        &mut state,
        false,
        &mut text,
        vec![Event::PointerMoved(over)],
    );
    let wheel = |lines: f32| {
        vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, lines * TABLE_ROW_H),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        }]
    };
    let (_, whole, _) = draw(&mut state, false, &mut text, wheel(-40.0));
    let mut last = whole;
    for _ in 0..30 {
        let (response, geometry, _) = draw(&mut state, false, &mut text, Vec::new());
        assert_eq!(response.edited, None);
        last = geometry;
    }
    let shown = last.all("table.line.0");
    assert!(
        shown.is_empty(),
        "the first rows are out of view: {shown:?}"
    );

    let (response, geometry, _) = draw(
        &mut state,
        false,
        &mut text,
        vec![Event::Text("7".to_owned())],
    );
    assert_eq!(response.edited, None);
    assert_eq!(text, "7", "the field took what was typed");

    let row = (0..ROWS)
        .filter(|row| *row != 1)
        .find_map(|row| {
            geometry
                .one(&format!("table.line.{row}"))
                .filter(|line| line.top() > height)
        })
        .expect("a row in view");
    let edited = [click(Pos2::new(over.x, row.center().y)), Vec::new()]
        .into_iter()
        .find_map(|events| draw(&mut state, false, &mut text, events).0.edited);
    assert_eq!(edited, Some(EditOutcome::Left));
    assert_eq!(text, "7");
}

#[test]
fn the_selection_follows_its_row_through_a_sort_and_a_refreshed_run() {
    let mut table = Keyed::new(9);
    let _ = table.click_row(4);
    let (_, geometry) = table.frame(Vec::new());
    let value_head = head(&geometry, 1);
    // Descending by value: two clicks.
    let _ = table.frame(click(value_head.center()));
    let _ = table.frame(click(value_head.center()));
    let (_, geometry) = table.frame(Vec::new());
    assert_eq!(shown(&geometry, 9), vec![8, 7, 6, 5, 4, 3, 2, 1, 0]);
    assert_eq!(table.state.selected_row(), Some(4), "a sort moves no index");
    assert_eq!(geometry.one("table.selected"), geometry.one("table.line.4"));

    // The run refreshed with its rows in reverse: the key finds row 4 at 4.
    let ctx = table.ctx.clone();
    let reversed = table.keys.iter().rev().cloned().collect::<Vec<_>>();
    let (response, _, _) = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("keyed", &table.columns, 9)
            .state(&mut table.state)
            .keys(&reversed)
            .show(ui, |row| named_row(8 - row))
    });
    assert!(!response.selection_changed);
    assert_eq!(table.state.selected_row(), Some(4));
    assert_eq!(table.state.selected_key(), Some(&RowKey::from("r4")));
    let shifted = keys_for(9)[1..].to_vec();
    let _ = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("keyed", &table.columns, 8)
            .state(&mut table.state)
            .keys(&shifted)
            .show(ui, |row| named_row(row + 1))
    });
    assert_eq!(
        table.state.selected_row(),
        Some(3),
        "the key moved up a row"
    );
    let gone = keys_for(4);
    let _ = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("keyed", &table.columns, 4)
            .state(&mut table.state)
            .keys(&gone)
            .show(ui, named_row)
    });
    assert_eq!(
        table.state.selection, None,
        "a row that left takes its selection"
    );
}

#[test]
fn a_head_click_sorts_stably_a_status_worst_first_and_the_third_restores_the_order() {
    let mut table = Keyed::new(7);
    let (_, geometry) = table.frame(Vec::new());
    let status = head(&geometry, 2);

    let _ = table.frame(click(status.center()));
    let (_, geometry) = table.frame(Vec::new());
    assert_eq!(
        shown(&geometry, 7),
        vec![0, 3, 6, 1, 2, 4, 5],
        "errors first, each tone in the page's order"
    );
    assert_eq!(
        table.state.sort,
        Some(Sort {
            column: 2,
            direction: SortDirection::Ascending
        })
    );
    let _ = table.frame(click(status.center()));
    let (_, geometry) = table.frame(Vec::new());
    assert_eq!(shown(&geometry, 7), vec![1, 2, 4, 5, 0, 3, 6]);
    let _ = table.frame(click(status.center()));
    let (_, geometry) = table.frame(Vec::new());
    assert_eq!(table.state.sort, None);
    assert_eq!(shown(&geometry, 7), (0..7).collect::<Vec<_>>());
}

/// A sorted table of many rows reads them all once per revision of its
/// rows, and after that only the rows in view: an idle frame over a run's
/// event history reads a screenful, not the history.
#[test]
fn a_sorted_table_reads_every_row_once_per_revision_and_then_only_its_view() {
    const ROWS: usize = 5_000;
    let ctx = context();
    let columns = named_columns();
    let mut state = TableState {
        sort: Some(Sort {
            column: 1,
            direction: SortDirection::Descending,
        }),
        ..TableState::default()
    };
    let reads = Counter::new(0usize);
    let draw = |revision: u64, state: &mut TableState| {
        frame(&ctx, WIDTH, Vec::new(), |ui| {
            DataTable::new("sorted", &columns, ROWS)
                .state(state)
                .revision(revision)
                .show(ui, |row| {
                    reads.set(reads.get() + 1);
                    named_row(row)
                })
        })
        .1
    };

    let geometry = draw(1, &mut state);
    assert!(reads.get() >= ROWS, "the sort read {} rows", reads.get());
    assert_eq!(shown(&geometry, ROWS)[..3], [ROWS - 1, ROWS - 2, ROWS - 3]);
    reads.set(0);
    let geometry = draw(1, &mut state);
    assert!(reads.get() < 100, "an idle frame read {} rows", reads.get());
    assert_eq!(shown(&geometry, ROWS)[..3], [ROWS - 1, ROWS - 2, ROWS - 3]);
    reads.set(0);
    let _ = draw(2, &mut state);
    assert!(
        reads.get() >= ROWS,
        "a new revision read {} rows",
        reads.get()
    );
}

#[test]
fn an_unsortable_column_and_a_table_without_state_keep_the_page_order() {
    let ctx = context();
    let mut columns = named_columns();
    columns[1] = Column::number("Value", 96.0).unsortable();
    let mut state = TableState::default();
    let geometry = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("plain", &columns, 5)
            .state(&mut state)
            .show(ui, named_row)
    })
    .1;
    let value = head(&geometry, 1);
    for _ in 0..2 {
        let _ = frame(&ctx, WIDTH, click(value.center()), |ui| {
            DataTable::new("plain", &columns, 5)
                .state(&mut state)
                .show(ui, named_row)
        });
    }
    assert_eq!(state.sort, None);

    let status = head(&geometry, 2);
    let stateless = |events| {
        frame(&ctx, WIDTH, events, |ui| {
            DataTable::new("stateless", &columns, 5).show(ui, named_row)
        })
        .1
    };
    let _ = stateless(click(status.center()));
    assert_eq!(shown(&stateless(Vec::new()), 5), (0..5).collect::<Vec<_>>());
}

#[test]
fn sort_keys_put_missing_values_last_either_way() {
    use std::cmp::Ordering::{Greater, Less};
    let missing = SortKey::Missing;
    let one = SortKey::Number(1.0);
    let nan = SortKey::Number(f64::NAN);
    for direction in [SortDirection::Ascending, SortDirection::Descending] {
        assert_eq!(missing.order(&one, direction), Greater);
        assert_eq!(nan.order(&one, direction), Greater);
        assert_eq!(one.order(&missing, direction), Less);
    }
    let error = SortKey::Status(Tone::Error.severity());
    let caution = SortKey::Status(Tone::Caution.severity());
    assert_eq!(error.order(&caution, SortDirection::Ascending), Less);
    assert_eq!(
        SortKey::Text("alpha".into())
            .order(&SortKey::Text("Beta".into()), SortDirection::Ascending),
        Less,
        "words compare without case"
    );
    assert_eq!(Cell::absent().sort_key(), SortKey::Missing);
    assert_eq!(
        Cell::text("Fail").toned(Tone::Error).sort_key(),
        SortKey::Status(Tone::Error.severity())
    );
}

fn groups() -> Vec<Group> {
    vec![Group::new("Typical", 0), Group::new("Slow", 3)]
}

#[test]
fn the_filter_hides_rows_and_the_groups_it_empties() {
    let ctx = context();
    let columns = named_columns();
    let groups = groups();
    let mut state = TableState {
        filter: "ROW 4".to_owned(),
        ..TableState::default()
    };
    let geometry = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("filtered", &columns, 6)
            .state(&mut state)
            .groups(&groups)
            .show(ui, named_row)
    })
    .1;
    assert_eq!(shown(&geometry, 6), vec![4]);
    assert!(
        geometry.one("table.group.Typical").is_none(),
        "an emptied group goes"
    );
    let slow = geometry
        .one("table.group.Slow")
        .expect("the group with a match stays");
    assert_eq!(
        geometry.one("table.line.4").map(|row| row.top()),
        Some(slow.bottom())
    );
}

#[test]
fn a_group_head_click_folds_it_and_the_fold_lives_in_the_state() {
    let ctx = context();
    let columns = named_columns();
    let groups = groups();
    let mut state = TableState::default();
    let draw = |state: &mut TableState, events| {
        frame(&ctx, WIDTH, events, |ui| {
            DataTable::new("grouped", &columns, 6)
                .state(state)
                .groups(&groups)
                .show(ui, named_row)
        })
        .1
    };
    let geometry = draw(&mut state, Vec::new());
    assert_eq!(shown(&geometry, 6), (0..6).collect::<Vec<_>>());
    let typical = geometry.one("table.group.Typical").expect("group head");
    assert_eq!(
        geometry.one("table.line.0").map(|row| row.top()),
        Some(typical.bottom())
    );

    let _ = draw(&mut state, click(typical.center()));
    assert!(state.is_folded("Typical"));
    let geometry = draw(&mut state, Vec::new());
    assert_eq!(
        shown(&geometry, 6),
        vec![3, 4, 5],
        "a folded group shows its head only"
    );
    assert!(geometry.one("table.group.Typical").is_some());

    // The page keeps the state between sessions: a copy folds the same.
    let mut restored = state.clone();
    let geometry = draw(&mut restored, Vec::new());
    assert_eq!(shown(&geometry, 6), vec![3, 4, 5]);
}

#[test]
fn rows_are_arranged_by_group_filter_and_a_stable_sort() {
    let groups = groups();
    let folded = BTreeSet::from(["Slow".to_owned()]);
    let lines = arrange(6, &groups, &folded, |row| row != 1, None);
    assert_eq!(
        lines,
        vec![
            Line::Group { group: 0, rows: 2 },
            Line::Row(0),
            Line::Row(2),
            Line::Group { group: 1, rows: 3 },
        ]
    );
    let keys = [2, 1, 2, 1, 0, 0];
    let order = |left: usize, right: usize| keys[left].cmp(&keys[right]);
    let lines = arrange(6, &[], &BTreeSet::new(), |_| true, Some(&order));
    assert_eq!(
        lines,
        [4, 5, 1, 3, 0, 2].map(Line::Row).to_vec(),
        "equal rows keep the page's order"
    );
    let ungrouped = arrange(
        4,
        &[Group::new("Late", 2)],
        &BTreeSet::new(),
        |_| true,
        None,
    );
    assert_eq!(
        ungrouped[..2],
        [Line::Row(0), Line::Row(1)],
        "rows before a group stand alone"
    );
}

#[test]
fn a_step_moves_among_the_rows_shown() {
    let shown = [4, 0, 2, 7];
    assert_eq!(step(&shown, Some(0), Step::Down, 2), Some(2));
    assert_eq!(step(&shown, Some(0), Step::Up, 2), Some(4));
    assert_eq!(step(&shown, Some(4), Step::Up, 2), Some(4));
    assert_eq!(step(&shown, Some(4), Step::PageDown, 2), Some(2));
    assert_eq!(step(&shown, Some(2), Step::Home, 2), Some(4));
    assert_eq!(step(&shown, Some(2), Step::End, 2), Some(7));
    assert_eq!(
        step(&shown, Some(9), Step::Down, 2),
        Some(4),
        "a hidden selection restarts"
    );
    assert_eq!(step(&shown, None, Step::End, 2), Some(7));
    assert_eq!(step(&[], Some(1), Step::Down, 2), None);
}

#[test]
fn ctrl_c_copies_the_selected_row_under_the_column_heads() {
    let mut table = Keyed::new(4);
    let _ = table.click_row(2);
    let ctx = table.ctx.clone();
    let (_, _, output) = frame(&ctx, WIDTH, vec![Event::Copy], |ui| {
        DataTable::new("keyed", &table.columns, 4)
            .state(&mut table.state)
            .keys(&table.keys)
            .show(ui, named_row)
    });
    let copied = output
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        });
    assert_eq!(
        copied.as_deref(),
        Some("Output\tValue\tPass/fail\nRow 2\t2.0\tPass")
    );
}

/// A box alone in its cell copies as what it says, and a cell whose words
/// are not what the row holds copies that.
#[test]
fn a_copied_row_carries_its_ticks_and_what_a_cell_says_it_copies() {
    let ctx = context();
    let columns = [
        Column::words("Name", 90.0),
        Column::words("Plot", 50.0),
        Column::words("Save", 50.0),
        Column::words("Value", 90.0),
    ];
    let mut state = TableState::default();
    state.select(0, None);
    let (_, _, output) = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("ticks", &columns, 1)
            .state(&mut state)
            .standard_rows()
            .copy_selection(true)
            .show(ui, |_| {
                vec![
                    Cell::text("vdd"),
                    Cell::empty().check(true),
                    Cell::empty().check(false),
                    Cell::text("1.8  2.0").copied_as("2.0"),
                ]
            })
    });
    assert!(output.platform_output.commands.iter().any(|command| {
        matches!(command, egui::OutputCommand::CopyText(text)
            if text == "Name\tPlot\tSave\tValue\nvdd\tyes\tno\t2.0")
    }));
}

#[test]
fn shortened_identifiers_keep_both_ends_and_copy_the_full_name() {
    let ctx = context();
    ctx.enable_accesskit();
    let names = ["threshold_00", "threshold_01", "gain"];
    let width = 84.0;
    let columns = [Column::words("Name", width).unsortable()];
    let mut state = TableState::default();
    state.select(1, None);
    let mut shown = Vec::new();
    let (_, _, output) = frame(&ctx, WIDTH, Vec::new(), |ui| {
        let font = theme::mono(crate::tokens::FS_1, theme::FontWeight::Regular);
        shown = names
            .map(|name| elide_middle(ui, name, &font, width - 2.0 * TABLE_EDGE_INSET))
            .to_vec();
        DataTable::new("identifiers", &columns, names.len())
            .state(&mut state)
            .standard_rows()
            .copy_selection(true)
            .show(ui, |row| vec![Cell::identifier(names[row])])
    });
    assert!(shown[0].starts_with("th") && shown[0].ends_with("_00"));
    assert!(shown[1].contains('…') && shown[1].ends_with("_01"));
    assert_eq!(shown[2], "gain");
    for text in shown {
        assert!(painted_at(&output, &text).is_some(), "{text}");
    }
    let platform = &output.platform_output;
    let tree = platform.accesskit_update.as_ref().unwrap();
    assert!(
        tree.nodes
            .iter()
            .any(|(_, node)| node.label() == Some("Name: threshold_01"))
    );
    assert!(platform.commands.iter().any(|command| matches!(command,
        egui::OutputCommand::CopyText(text) if text == "Name\nthreshold_01"
    )));
}

#[test]
fn a_double_click_and_a_secondary_click_report_the_cell_and_where() {
    let mut table = Keyed::new(4);
    let (_, geometry) = table.frame(Vec::new());
    let value = Pos2::new(
        cell(&geometry, 1).center().x,
        geometry.one("table.line.3").expect("row 3").center().y,
    );
    let mut events = click(value);
    events.extend(click(value));
    let (response, _) = table.frame(events);
    assert_eq!(
        response.double_clicked,
        Some(CellRef {
            row: 3,
            column: Some(1)
        })
    );
    let _ = table.frame(Vec::new());
    let (response, _) = table.frame(press(value, PointerButton::Secondary));
    let menu = response.context_menu.expect("a context menu request");
    assert_eq!(
        menu.cell,
        CellRef {
            row: 3,
            column: Some(1)
        }
    );
    assert_eq!(menu.position, value);
    assert_eq!(table.state.selected_row(), Some(3));

    let (response, _) = table.frame(vec![key_with(Key::F10, Modifiers::SHIFT)]);
    assert_eq!(
        response.context_menu.map(|menu| menu.cell.row),
        Some(3),
        "Shift+F10 asks for the selected row's menu"
    );
}

#[test]
fn cell_selection_follows_the_click_and_the_left_and_right_keys() {
    let ctx = context();
    let columns = named_columns();
    let mut state = TableState::default();
    let draw = |state: &mut TableState, events| {
        frame(&ctx, WIDTH, events, |ui| {
            DataTable::new("cells", &columns, 3)
                .state(state)
                .cell_selection()
                .show(ui, named_row)
        })
        .1
    };
    let geometry = draw(&mut state, Vec::new());
    let target = Pos2::new(
        cell(&geometry, 1).center().x,
        geometry.one("table.line.1").expect("row").center().y,
    );
    let _ = draw(&mut state, click(target));
    let _ = draw(&mut state, Vec::new());
    assert_eq!(state.selected_column(), Some(1));
    let _ = draw(&mut state, vec![key(Key::ArrowRight)]);
    assert_eq!(state.selected_column(), Some(2));
    let _ = draw(&mut state, vec![key(Key::ArrowRight)]);
    assert_eq!(
        state.selected_column(),
        Some(2),
        "Right stops at the last column"
    );
    let _ = draw(&mut state, vec![key(Key::ArrowLeft)]);
    let _ = draw(&mut state, vec![key(Key::ArrowLeft)]);
    assert_eq!(state.selected_column(), Some(0));
}

/// Twelve 120-point columns, wider than the 1100-point page.
fn wide_columns(count: usize, width: f32) -> Vec<Column> {
    (0..count)
        .map(|index| Column::number(format!("P{index}"), width))
        .collect()
}

fn wide_row(columns: usize) -> impl Fn(usize) -> Vec<Cell> {
    move |row| {
        (0..columns)
            .map(|column| Cell::number(format!("{row}:{column}")))
            .collect()
    }
}

#[test]
fn frozen_columns_keep_their_place_while_the_rest_scroll_under_them() {
    let ctx = context();
    let columns = wide_columns(12, 120.0);
    let mut state = TableState::default();
    let draw = |state: &mut TableState| {
        frame(&ctx, WIDTH, Vec::new(), |ui| {
            DataTable::new("frozen", &columns, 3)
                .state(state)
                .freeze(2)
                .show(ui, wide_row(12))
        })
        .1
    };
    let before = draw(&mut state);
    state.scroll_x = 300.0;
    let after = draw(&mut state);
    assert_eq!(state.scroll_x, 300.0);
    for frozen in 0..2 {
        assert_eq!(
            cell(&before, frozen),
            cell(&after, frozen),
            "column {frozen} stays"
        );
        assert_eq!(head(&before, frozen), head(&after, frozen));
    }
    assert_eq!(cell(&after, 5).left(), cell(&before, 5).left() - 300.0);
    for scrolled in [5, 8] {
        assert_eq!(
            head(&after, scrolled).x_range(),
            cell(&after, scrolled).x_range(),
            "column {scrolled}'s head is over it"
        );
    }
    // Columns 2 and 3 scrolled under the frozen ones, which end at 240.
    assert!(after.one("table.cell.2").is_none());
    assert!(after.one("table.cell.3").is_none());
    assert!(cell(&after, 4).right() > 240.0);
    assert_eq!(cell(&after, 1).right(), 240.0);
}

/// A narrow table shows its pinned column directly after the first and keeps
/// it put with it while the values scroll; the page's memory and the response
/// still name columns in the page's order. A wider table keeps the order.
#[test]
fn a_narrow_table_keeps_its_pinned_column_beside_the_first() {
    let ctx = context();
    let mut columns = wide_columns(8, 120.0);
    columns.push(Column::words("Status", 80.0));
    let pinned = columns.len() - 1;
    let mut state = TableState {
        sort: Some(Sort {
            column: 3,
            direction: SortDirection::Descending,
        }),
        ..TableState::default()
    };
    let draw = |state: &mut TableState, width: f32, events: Vec<Event>| {
        frame(&ctx, width, events, |ui| {
            DataTable::new("pinned", &columns, 3)
                .state(state)
                .freeze(1)
                .pin_when_narrow(pinned)
                .cell_selection()
                .show(ui, wide_row(9))
        })
    };
    let (_, before, _) = draw(&mut state, 390.0, Vec::new());
    let name = head(&before, 0);
    let status = before
        .one("table.pinned")
        .expect("the pinned column's head");
    assert_eq!(status, head(&before, pinned));
    assert_eq!(
        status.left(),
        name.right(),
        "the pinned column follows the name"
    );
    assert!(
        status.right() <= 390.0,
        "the pinned column is in view: {status:?}"
    );
    assert!(head(&before, 1).left() >= status.right());

    state.scroll_x = 200.0;
    let (_, after, _) = draw(&mut state, 390.0, Vec::new());
    assert_eq!(head(&after, pinned), status, "the pinned column stays put");
    assert_eq!(cell(&after, pinned).x_range(), status.x_range());
    assert_eq!(
        state.sort.map(|sort| sort.column),
        Some(3),
        "the sort names the page's column"
    );

    let (response, _, _) = draw(
        &mut state,
        390.0,
        press(cell(&after, pinned).center(), PointerButton::Secondary),
    );
    assert_eq!(
        response.context_menu.map(|menu| menu.cell.column),
        Some(Some(pinned)),
        "a press on the pinned column names the page's column"
    );
    assert_eq!(state.selected_column(), Some(pinned));

    let (_, desktop, _) = draw(&mut state, WIDTH, Vec::new());
    assert!(
        head(&desktop, pinned).left() > head(&desktop, 7).left(),
        "a wider table keeps the page's order"
    );

    // Narrowness is the table's own width: one in a phone-wide column of a
    // wide window pins too.
    let (_, column, _) = frame(&ctx, WIDTH, Vec::new(), |ui| {
        let rect = egui::Rect::from_min_size(ui.max_rect().min, vec2(390.0, HEIGHT));
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            DataTable::new("pinned", &columns, 3)
                .state(&mut state)
                .freeze(1)
                .pin_when_narrow(pinned)
                .cell_selection()
                .show(ui, wide_row(9))
        })
        .inner
    });
    assert_eq!(
        head(&column, pinned).left(),
        head(&column, 0).right(),
        "a phone-wide table in a wide window pins its column"
    );
}

#[test]
fn a_wide_cross_tab_paints_only_the_columns_in_view() {
    let ctx = context();
    let columns = wide_columns(500, 96.0);
    let read = Counter::new(0_usize);
    let mut state = TableState::default();
    let row = wide_row(500);
    let (_, geometry, output) = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("cross", &columns, 40)
            .state(&mut state)
            .freeze(1)
            .max_height(TABLE_HEAD_H + 12.0 * TABLE_ROW_H)
            .show(ui, |index| {
                read.set(read.get() + 1);
                row(index)
            })
    });
    let painted = (0..500)
        .filter(|column| geometry.one(&format!("table.cell.{column}")).is_some())
        .collect::<Vec<_>>();
    // 1100 points of 96-point columns: twelve, and a thirteenth part shown.
    assert!(painted.len() <= 13, "painted columns {painted:?}");
    assert_eq!(painted[0], 0);
    let cells = (0..500)
        .map(|column| geometry.all(&format!("table.cell.{column}")).len())
        .sum::<usize>();
    let rows = geometry.all("table.row").len();
    assert!(rows <= 14, "{rows} rows laid out");
    assert_eq!(cells, rows * painted.len());
    assert!(read.get() <= 14, "{} rows read", read.get());
    assert!(
        output.shapes.len() < 2_000,
        "{} shapes for one frame",
        output.shapes.len()
    );
    let heads = (0..500)
        .filter(|column| geometry.one(&format!("table.head.{column}")).is_some())
        .count();
    assert_eq!(heads, painted.len());
}

#[test]
fn the_visible_columns_follow_the_scroll() {
    let columns = Columns::new(vec![100.0; 10], 2, 500.0);
    assert_eq!(columns.scrolled_in_view(0.0, 500.0), 2..5);
    // Scrolled 150: content 350..650 shows right of the freeze edge.
    assert_eq!(columns.scrolled_in_view(150.0, 500.0), 3..7);
    assert_eq!(
        columns.in_view(150.0, 500.0).collect::<Vec<_>>(),
        vec![0, 1, 3, 4, 5, 6]
    );
    assert_eq!(columns.column_at(150.0, 150.0), Some(1), "a frozen column");
    assert_eq!(columns.column_at(250.0, 150.0), Some(4));
    assert_eq!(
        columns.reveal(2, 150.0, 500.0),
        0.0,
        "a column under the freeze edge"
    );
    assert_eq!(
        columns.reveal(8, 0.0, 500.0),
        400.0,
        "a column past the right edge"
    );
    assert_eq!(
        columns.reveal(4, 150.0, 500.0),
        150.0,
        "a column in view stays"
    );
    let squeezed = Columns::new(vec![100.0; 4], 3, 320.0);
    assert_eq!(
        squeezed.frozen(),
        0,
        "no frozen column when the rest would have no room"
    );
}

/// Press on `from`, move to `to` and let go, over three frames as a hand
/// does: egui starts a drag only once the press has moved.
fn drag(table: &mut Keyed, from: Pos2, to: Pos2) {
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let _ = table.frame(vec![Event::PointerMoved(from), button(from, true)]);
    let _ = table.frame(vec![Event::PointerMoved(to)]);
    let _ = table.frame(vec![button(to, false)]);
}

#[test]
fn a_dragged_edge_sizes_its_column_and_the_room_after_the_columns_gives_way() {
    let mut table = Keyed::new(4);
    let (_, geometry) = table.frame(Vec::new());
    let name = head(&geometry, 0);
    let value = head(&geometry, 1);
    let edge = geometry
        .one("table.edge.1")
        .expect("the value column's edge");
    assert!(edge.contains(value.right_center()));
    assert!(
        geometry.one("table.edge.2").is_some(),
        "room stands after the last column, so its edge drags too"
    );

    drag(
        &mut table,
        value.right_center(),
        value.right_center() + vec2(40.0, 0.0),
    );
    let (_, geometry) = table.frame(Vec::new());
    assert_eq!(table.state.widths.get(&1), Some(&(value.width() + 40.0)));
    assert_eq!(head(&geometry, 1).width(), value.width() + 40.0);
    assert_eq!(
        head(&geometry, 0).width(),
        name.width(),
        "the name column keeps its width; the room after the columns gives"
    );
    assert_eq!(
        cell(&geometry, 1).width(),
        head(&geometry, 1).width(),
        "the rows follow their head"
    );
    assert_eq!(table.state.sort, None, "a drag on an edge is not a sort");

    // Never narrower than a letter between its pads.
    let value = head(&geometry, 1);
    drag(
        &mut table,
        value.right_center(),
        value.left_center() - vec2(80.0, 0.0),
    );
    let (_, geometry) = table.frame(Vec::new());
    assert_eq!(head(&geometry, 1).width(), MIN_COLUMN_W);
}

#[test]
fn a_table_without_state_has_no_edges_to_drag() {
    let ctx = context();
    let columns = named_columns();
    let (_, geometry, _) = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("plain", &columns, 3).show(ui, named_row)
    });
    assert!(geometry.all("table.edge.0").is_empty());
}

#[test]
fn an_unsaved_cell_carries_the_dot_after_its_words_and_says_so() {
    let ctx = context();
    ctx.enable_accesskit();
    let columns = named_columns();
    let draw = |ui: &mut egui::Ui| {
        DataTable::new("unsaved", &columns, 2).show(ui, |row| {
            let mut cells = named_row(row);
            if row == 1 {
                cells[0] = Cell::text("Row 1").unsaved();
            }
            cells
        })
    };
    let _ = frame(&ctx, WIDTH, Vec::new(), draw);
    let (_, geometry, output) = frame(&ctx, WIDTH, Vec::new(), draw);
    let dots = geometry.all("table.unsaved");
    assert_eq!(dots.len(), 1, "only the unsaved row is marked");
    let line = geometry.one("table.line.1").expect("row 1");
    assert!(line.contains(dots[0].center()));
    assert!(dots[0].left() < cell(&geometry, 0).right());
    let spoken = output
        .platform_output
        .accesskit_update
        .expect("the frame publishes its tree")
        .nodes
        .iter()
        // A row that only reads is announced by its value, one that answers a
        // click by its label.
        .filter_map(|(_, node)| node.label().or(node.value()).map(str::to_owned))
        .collect::<Vec<_>>();
    assert!(
        spoken
            .iter()
            .any(|label| label.starts_with("Output: Row 1, unsaved changes")),
        "{spoken:?}"
    );
}

/// A lock beside a cell's words is a state and is read after them. A
/// chevron only marks a select: a reader hears the select's words, never
/// "Move down".
#[test]
fn a_trailing_lock_is_read_and_a_select_chevron_is_not() {
    let ctx = context();
    ctx.enable_accesskit();
    let columns = named_columns();
    let draw = |ui: &mut egui::Ui| {
        DataTable::new("trailing", &columns, 2).show(ui, |row| {
            let mut cells = named_row(row);
            cells[0] = if row == 0 {
                Cell::text("Row 0").trailing(Icon::Lock)
            } else {
                Cell::text("Row 1").trailing(Icon::ChevronDown).editable()
            };
            cells
        })
    };
    let _ = frame(&ctx, WIDTH, Vec::new(), draw);
    let (_, _, output) = frame(&ctx, WIDTH, Vec::new(), draw);
    let spoken = output
        .platform_output
        .accesskit_update
        .expect("the frame publishes its tree")
        .nodes
        .iter()
        .filter_map(|(_, node)| node.label().or(node.value()).map(str::to_owned))
        .collect::<Vec<_>>();
    assert!(
        spoken
            .iter()
            .any(|label| label.starts_with("Output: Row 0, Read-only")),
        "{spoken:?}"
    );
    assert!(
        spoken
            .iter()
            .any(|label| label.starts_with("Output: Row 1")),
        "{spoken:?}"
    );
    assert!(
        !spoken.iter().any(|label| label.contains("Move down")),
        "{spoken:?}"
    );
}

/// A column of readings ends every row's digits at one x: a reading printed
/// without a prefix keeps its prefix's slot blank before its unit, one glyph
/// wide, so `1.144 V` sets as `1.144  V` under `604.8 mV`, digit over digit
/// and unit under unit. The cell's words stay the reading as printed.
#[test]
fn a_quantity_column_ends_its_digits_at_one_x() {
    let ctx = context();
    let columns = vec![Column::name("Signal", 120.0), Column::number("A", 120.0)];
    let readings = ["604.8 mV", "1.144 V", "\u{2212}3.00 dB", "0.5000"];
    let (_, geometry, _) = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("readings", &columns, readings.len()).show(ui, |row| {
            vec![
                Cell::text(format!("Row {row}")),
                Cell::quantity(readings[row]),
            ]
        })
    });
    let rights = geometry.all("table.right.readings.1");
    assert_eq!(rights.len(), readings.len(), "{rights:?}");
    let edge = rights[0].right();
    // Both readings span four digits, a point, a space, a prefix's room and
    // a unit in one mono face, set on one edge: the bare unit's reading
    // spans the prefixed one's whole width, its digits ending where theirs
    // do and its unit standing under theirs.
    assert!((rights[1].right() - edge).abs() < 0.01, "{rights:?}");
    assert!(
        (rights[1].left() - rights[0].left()).abs() < 0.01,
        "{rights:?}"
    );
    // A unit that never takes a prefix, and a bare number, keep no room.
    assert!((rights[2].right() - edge).abs() < 0.01, "{rights:?}");
    assert!((rights[3].right() - edge).abs() < 0.01, "{rights:?}");
    assert_eq!(Cell::quantity("1.144 V").text, "1.144 V");
}

/// A right-click asks for the row's menu wherever on the row it lands: on a
/// cell that opens for entry and on a check box, which take a press of their
/// own, as on a cell that only reads. The row is selected first, and nothing
/// opens or ticks.
#[test]
fn a_right_click_on_an_editable_cell_or_a_check_box_asks_for_its_rows_menu() {
    let ctx = context();
    let columns = vec![
        Column::name("Output", 160.0),
        Column::number("Value", 96.0),
        Column::words("Saved", 70.0),
    ];
    let cells = |row: usize| {
        vec![
            Cell::text(format!("Row {row}")),
            Cell::number("1.0").editable(),
            Cell::empty().check(row == 1),
        ]
    };
    let mut state = TableState::default();
    let draw = |state: &mut TableState, events| {
        frame(&ctx, WIDTH, events, |ui| {
            DataTable::new("menus", &columns, 4)
                .state(state)
                .show(ui, cells)
        })
    };
    let (_, geometry, _) = draw(&mut state, Vec::new());
    let line = |row: usize| {
        geometry
            .one(&format!("table.line.{row}"))
            .expect("the row is in view")
    };
    for (column, row) in [(0, 3), (1, 2), (2, 1)] {
        let at = Pos2::new(cell(&geometry, column).center().x, line(row).center().y);
        let (response, _, _) = draw(&mut state, press(at, PointerButton::Secondary));
        let menu = response
            .context_menu
            .unwrap_or_else(|| panic!("a right-click on column {column} asks for no menu"));
        assert_eq!(
            menu.cell,
            CellRef {
                row,
                column: Some(column)
            }
        );
        assert_eq!(menu.position, at);
        assert_eq!(state.selected_row(), Some(row), "the row is selected first");
        assert_eq!(response.edit, None, "a right-click opens no cell");
        assert_eq!(response.checked, None, "nor ticks a box");
        let _ = draw(&mut state, Vec::new());
    }
}

#[test]
fn a_readings_unit_is_muted_with_its_prefix() {
    let split = |text: &str, unit: &str| {
        reading_runs(text, unit)
            .into_iter()
            .map(|run| match run {
                TextRun::Value(text) => format!("[{text}]"),
                TextRun::Muted(text) => format!("({text})"),
                TextRun::Struck(text) => format!("-{text}-"),
                TextRun::Found(text) => format!("*{text}*"),
            })
            .collect::<String>()
    };
    assert_eq!(split("4.121 kHz", "Hz"), "[4.121]( kHz)");
    assert_eq!(split("94.86 mV", "V"), "[94.86]( mV)");
    assert_eq!(split("\u{2212}6.20 dB", "dB"), "[\u{2212}6.20]( dB)");
    assert_eq!(split("33.31 \u{b5}V rms", "V"), "[33.31]( \u{b5}V rms)");
    assert_eq!(split("24.27\u{b0}", "\u{b0}"), "[24.27](\u{b0})");
    assert_eq!(split("1.650", ""), "[1.650]");
}

#[test]
fn a_menu_open_over_the_table_takes_the_keys_and_gives_them_back_when_it_closes() {
    let mut table = Keyed::new(6);
    let _ = table.click_row(1);
    let Keyed {
        ctx,
        columns,
        keys,
        rows,
        state,
        ..
    } = &mut table;
    // The table and, while `open`, a row's menu over it.
    let mut frame_with_menu = |events: Vec<Event>, open: bool| {
        frame(ctx, WIDTH, events, |ui| {
            let response = DataTable::new("keyed", columns, *rows)
                .state(state)
                .keys(keys)
                .show(ui, named_row);
            if open {
                crate::widgets::menu_popup_at(
                    egui::Id::new("row menu"),
                    ui.ctx().clone(),
                    Pos2::new(400.0, 200.0),
                    ui.layer_id(),
                )
                .open(true)
                .show(|ui| {
                    let _ = ui.button("Plot");
                    let _ = ui.button("Copy");
                });
            }
            response
        })
        .0
    };
    for _ in 0..2 {
        let _ = frame_with_menu(Vec::new(), true);
    }
    for pressed in [
        Key::ArrowDown,
        Key::ArrowDown,
        Key::Enter,
        Key::Delete,
        Key::End,
    ] {
        let response = frame_with_menu(vec![key(pressed)], true);
        assert!(
            !response.selection_changed
                && response.activate.is_none()
                && response.edit.is_none()
                && !response.delete,
            "{pressed:?} reached the table under the menu"
        );
    }
    for _ in 0..3 {
        let _ = frame_with_menu(Vec::new(), false);
    }
    let response = frame_with_menu(vec![key(Key::ArrowDown)], false);
    assert!(
        response.selection_changed,
        "the table has the keyboard back"
    );
    assert_eq!(state.selected_row(), Some(2));
}

/// A pinned first group stays under the head in the page's order while the
/// rows after it sort and scroll under it.
#[test]
fn a_pinned_first_group_stands_under_the_head_while_the_rest_sort() {
    let ctx = context();
    let columns = named_columns();
    let keys = keys_for(40);
    let groups = [Group::new("Statistics", 0), Group::new("Trials", 3)];
    let mut state = TableState {
        sort: Some(Sort {
            column: 1,
            direction: SortDirection::Descending,
        }),
        ..TableState::default()
    };
    let draw = |state: &mut TableState| {
        frame(&ctx, WIDTH, Vec::new(), |ui| {
            DataTable::new("pinned", &columns, 40)
                .state(state)
                .keys(&keys)
                .groups(&groups)
                .pin_first_group()
                .max_height(300.0)
                .reveal_selection(true)
                .show(ui, named_row)
        })
        .1
    };
    let _ = draw(&mut state);
    let geometry = draw(&mut state);
    let order = shown(&geometry, 40);
    assert_eq!(
        order[..3],
        [0, 1, 2],
        "the pinned rows keep the page's order"
    );
    assert_eq!(order[3..6], [39, 38, 37], "the rest sort");
    let head = head(&geometry, 0);
    let first = geometry.one("table.line.0").expect("a pinned row");
    assert!(first.top() > head.bottom() - 0.5 && first.top() < head.bottom() + 40.0);
    let second = geometry.one("table.line.1").expect("a pinned row");

    // Scrolled to the last row, row 3, the pinned rows still stand under
    // the head.
    state.selection = Some(Selection {
        row: 3,
        key: Some(keys[3].clone()),
        column: None,
    });
    let _ = draw(&mut state);
    let geometry = draw(&mut state);
    let line = |row: usize| geometry.one(&format!("table.line.{row}"));
    assert_eq!(line(1), Some(second), "the pinned rows stay put");
    let pinned_bottom = line(2).expect("a pinned row").bottom();
    let last = line(3).expect("the last row is drawn");
    assert!(
        last.top() >= pinned_bottom - 0.5,
        "{last:?} under {pinned_bottom}"
    );
    // Rows scrolled out of view are laid out behind the pinned block, and
    // clipped there.
    assert!(
        line(39).is_none_or(|row| row.bottom() <= pinned_bottom + 0.5),
        "the first sorted row has scrolled away"
    );
}

/// A table in a panel that scrolls shows every row and scrolls nothing of its
/// own, so the row asked for is brought into view by the panel.
#[test]
fn a_panel_that_scrolls_brings_the_row_asked_for_into_view() {
    let ctx = context();
    let columns = named_columns();
    let mut state = TableState::default();
    state.select(150, None);
    let mut draw = |reveal: bool| {
        frame(&ctx, WIDTH, Vec::new(), |ui| {
            egui::ScrollArea::vertical()
                .show(ui, |ui| {
                    crate::panels::panel_body(ui, |ui| {
                        DataTable::new("in a panel", &columns, 200)
                            .state(&mut state)
                            .reveal_selection(reveal)
                            .show(ui, named_row)
                    })
                })
                .inner
        })
        .1
    };
    let _ = draw(false);
    let before = draw(false);
    assert!(
        before.one("table.line.150").is_none(),
        "row 151 is far under the panel's edge"
    );
    let _ = draw(true);
    // The panel moves there over a few frames.
    let mut after = draw(false);
    for _ in 0..60 {
        after = draw(false);
    }
    let row = after.one("table.line.150").expect("row 151 is drawn");
    assert!(
        row.top() >= 0.0 && row.bottom() <= HEIGHT + 0.5,
        "row 151 is in view: {row:?}"
    );
}

/// Rows take the height the page asks, a tall row its own, and a group's
/// band keeps a line's height.
#[test]
fn rows_take_the_height_asked_and_bands_keep_theirs() {
    let ctx = context();
    let columns = named_columns();
    let groups = [Group::new("First", 0), Group::new("Second", 3)];
    let tall = [(1, 60.0)];
    let geometry = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("tall", &columns, 6)
            .groups(&groups)
            .row_height(36.0)
            .tall_rows(&tall)
            .show(ui, named_row)
    })
    .1;
    let line = |row: usize| geometry.one(&format!("table.line.{row}")).expect("drawn");
    assert_eq!(line(0).height(), 36.0);
    assert_eq!(line(1).height(), 60.0);
    assert_eq!(line(2).top(), line(1).bottom());
    let band = line(3).top() - line(2).bottom();
    assert!(
        band > 0.0 && band < 36.0,
        "a band keeps a line's height: {band}"
    );
}

/// A row's note about one of its cells stands on the row's own line, after
/// the cell's words and past the error's mark, centred as the words are, and
/// the row keeps its height. From the last column it runs on to the table's
/// edge whole; where a column follows, it stops at the cell's edge, cut. It
/// is read out whole as an error either way.
#[test]
fn a_rows_note_follows_its_cells_words_on_the_rows_line() {
    let ctx = context();
    ctx.enable_accesskit();
    let sentence = "2 values, but Row 1 is paired with Row 2, which has 3.";
    let row_h = 28.0;
    let notes = [(1, 1, sentence.to_owned())];
    for last in [true, false] {
        let mut columns = vec![
            Column::words("Output", 100.0),
            Column::words("Values", 160.0),
        ];
        if !last {
            columns.push(Column::name("Rest", 160.0));
        }
        let draw = |ui: &mut egui::Ui| {
            DataTable::new("noted", &columns, 3)
                .row_height(row_h)
                .row_notes(&notes)
                .show(ui, |row| {
                    vec![
                        Cell::text(format!("Row {row}")),
                        Cell::text(format!("{row}, {row}")),
                        Cell::empty(),
                    ]
                })
        };
        let _ = frame(&ctx, WIDTH, Vec::new(), draw);
        let (_, geometry, output) = frame(&ctx, WIDTH, Vec::new(), draw);
        let line = geometry.one("table.line.1").expect("row 1");
        assert_eq!(line.height(), row_h, "the row keeps its height");
        let (note, cut) = note_at(&output, sentence).expect("the note is painted");
        let values = painted_at(&output, "1, 1").expect("the noted cell's words");
        assert!(
            (note.center().y - values.center().y).abs() <= 1.0,
            "the note is centred on the row's line: {note:?}, {values:?}"
        );
        let from = values.right() + CELL_PAD * 1.5 + crate::widgets::PROBLEM_MARK_ADVANCE;
        assert!(
            (note.left() - from).abs() < 1.0,
            "the note follows the words past the mark: {note:?}, {values:?}"
        );
        if last {
            assert!(!cut, "from the last column the note runs on whole");
            assert!(note.right() <= line.right() - CELL_PAD + 0.5, "{note:?}");
        } else {
            let edge = cell(&geometry, 1).right() - CELL_PAD;
            assert!(cut, "a column follows: the note is cut");
            assert!(note.right() <= edge + 0.5, "{note:?} ends by {edge}");
        }
        let spoken = output
            .platform_output
            .accesskit_update
            .expect("the frame publishes its tree")
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label().or(node.value()).map(str::to_owned))
            .collect::<Vec<_>>();
        assert!(spoken.contains(&format!("Error: {sentence}")), "{spoken:?}");
    }
}

/// Where the note saying `sentence` was painted, and whether it was cut.
fn note_at(output: &egui::FullOutput, sentence: &str) -> Option<(Rect, bool)> {
    fn find(shape: &egui::Shape, sentence: &str) -> Option<(Rect, bool)> {
        match shape {
            egui::Shape::Text(text) if text.galley.job.text == sentence => Some((
                Rect::from_min_size(text.pos, text.galley.size()),
                text.galley.elided,
            )),
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, sentence)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|clipped| find(&clipped.shape, sentence))
}

/// Where `words` were painted, the first time.
fn painted_at(output: &egui::FullOutput, words: &str) -> Option<Rect> {
    fn find(shape: &egui::Shape, words: &str) -> Option<Rect> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == words => {
                Some(Rect::from_min_size(text.pos, text.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, words)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|clipped| find(&clipped.shape, words))
}

/// A table whose rows scroll keeps its last column's words clear of the
/// scroll bar floating over its right edge, at the bar's widest and its
/// margin, and they stand there whether the rows scroll or not; the head
/// lines up with them.
#[test]
fn the_last_columns_words_clear_the_scroll_bar_and_stay_put() {
    let ctx = context();
    // A reading column takes the room, so the last column meets the edge
    // the bar floats over.
    let columns = vec![
        Column::reading("Output", 160.0),
        Column::number("Value", 96.0),
    ];
    let row = |row: usize| {
        vec![
            Cell::text(format!("Row {row}")),
            Cell::number(format!("{row}.0")),
        ]
    };
    let right_of = |rows: usize| {
        let mut drawn = None;
        for _ in 0..2 {
            drawn = Some(frame(&ctx, 600.0, Vec::new(), |ui| {
                DataTable::new("clears", &columns, rows)
                    .max_height(240.0)
                    .show(ui, row)
            }));
        }
        let (_, geometry, output) = drawn.expect("two frames");
        let value = painted_at(&output, "1.0").expect("row 1's value is painted");
        let head = painted_at(&output, "Value").expect("the head is painted");
        (cell(&geometry, 1).right(), value.right(), head.right())
    };
    let bar = ctx.global_style().spacing.scroll;
    let reach = bar.bar_width + bar.bar_outer_margin + bar.bar_inner_margin;
    let (edge, scrolled, head) = right_of(200);
    assert!(
        edge - scrolled >= reach - 0.5,
        "the value ends {} short of the edge, inside the bar's {reach}",
        edge - scrolled
    );
    assert!(
        (head - scrolled).abs() < 1.0,
        "head {head}, value {scrolled}"
    );
    let (_, fits, _) = right_of(3);
    assert!(
        (fits - scrolled).abs() < 0.5,
        "a table that fits puts its value at {fits}, one that scrolls at {scrolled}"
    );
}

/// A name column is as wide as its head and its widest name, no wider: the
/// room the columns leave stands after the last of them.
#[test]
fn a_name_column_stops_at_its_widest_name_and_the_room_stays_after_the_columns() {
    let ctx = context();
    let columns = named_columns();
    let long = "a name far longer than its column's least width";
    let row = |row: usize| {
        let mut cells = named_row(row);
        if row == 1 {
            cells[0] = Cell::text(long);
        }
        cells
    };
    let mut drawn = None;
    for _ in 0..2 {
        drawn = Some(frame(&ctx, WIDTH, Vec::new(), |ui| {
            DataTable::new("fits", &columns, 4).show(ui, row)
        }));
    }
    let (_, geometry, output) = drawn.expect("two frames");
    let name = cell(&geometry, 0);
    let words = painted_at(&output, long).expect("the long name is painted whole");
    let after = name.right() - words.right();
    assert!(
        (CELL_PAD - 0.5..=CELL_PAD + 1.5).contains(&after),
        "the name ends {after} short of its column's edge"
    );
    let last = head(&geometry, 2);
    assert!(
        WIDTH - last.right() > 200.0,
        "the room stays after the last column, which ends at {}",
        last.right()
    );
}

/// A band states the count its page gives in place of its rows, the things
/// a tree's top rows name however many of their children show; a band given
/// none counts its rows.
#[test]
fn a_band_states_the_count_its_page_gives_or_its_rows() {
    let ctx = context();
    let columns = named_columns();
    let groups = [Group::new("Typical", 0).counting(12), Group::new("Slow", 3)];
    let (_, geometry, output) = frame(&ctx, WIDTH, Vec::new(), |ui| {
        DataTable::new("counting", &columns, 5)
            .groups(&groups)
            .show(ui, named_row)
    });
    let typical = geometry.one("table.group.Typical").expect("group head");
    let slow = geometry.one("table.group.Slow").expect("group head");
    let twelve = painted_at(&output, "12").expect("the given count is painted");
    let two = painted_at(&output, "2").expect("the rows are counted");
    assert!(typical.y_range().contains(twelve.center().y));
    assert!(slow.y_range().contains(two.center().y));
    assert!(painted_at(&output, "3").is_none());
}

/// A button cell answers a press itself, by its row and column: the press
/// is not a click on the row.
#[test]
fn a_button_cell_reports_its_press_and_not_the_rows() {
    let ctx = context();
    let columns = [
        Column::name("File", 160.0),
        Column::name("", 120.0).unsortable(),
    ];
    let draw = |ui: &mut egui::Ui| {
        DataTable::new("files", &columns, 3)
            .standard_rows()
            .show(ui, |row| {
                vec![
                    Cell::text(format!("f{row}.va")),
                    if row == 1 {
                        Cell::button("Locate\u{2026}")
                    } else {
                        Cell::empty()
                    },
                ]
            })
    };
    let (_, geometry, _) = frame(&ctx, WIDTH, Vec::new(), draw);
    let buttons = geometry.all("table.button.1.1");
    assert_eq!(buttons.len(), 1, "row 1's button is drawn once");
    let (response, _, _) = frame(&ctx, WIDTH, click(buttons[0].center()), draw);
    assert_eq!(response.pressed, Some((1, 1)));
    assert_eq!(response.clicked, None, "the button is not the row");
}

#[test]
fn a_standalone_row_action_is_visible_and_clickable_without_selection() {
    use crate::icons::Icon;
    let ctx = context();
    let columns = [Column::number("Frequency", 120.0), Column::words("", 38.0)];
    let draw = |ui: &mut egui::Ui| {
        DataTable::new("frequencies", &columns, 3)
            .standard_rows()
            .cell_selection()
            .show(ui, |row| {
                vec![
                    Cell::number(row.to_string()).editable(),
                    Cell::empty().action(Icon::Trash, format!("Remove entry {}", row + 1)),
                ]
            })
    };
    let (_, geometry, _) = frame(&ctx, WIDTH, Vec::new(), draw);
    for row in 0..3 {
        assert!(geometry.one(&format!("table.action.{row}.1")).is_some());
    }
    let position = geometry.one("table.action.1.1").unwrap().center();
    let (response, _, _) = frame(&ctx, WIDTH, click(position), draw);
    assert_eq!(response.pressed, Some((1, 1)));
    assert_eq!(response.edit, None);
    assert_eq!(response.clicked, None);
}
