//! Check-box columns: each box in a row is a target of its own and reports
//! its row and column, Space ticks the selected cell's box, and a check
//! column's head box sets or clears the whole column.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, vec2};

use super::*;
use crate::probe::{Geometry, pass};
use crate::widgets::CheckState;

const WIDTH: f32 = 900.0;
const HEIGHT: f32 = 400.0;
const ROWS: usize = 4;
/// Where the two check columns stand among the page's columns.
const PLOT: usize = 2;
const SAVE: usize = 3;

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    crate::Theme::default().apply(&ctx);
    ctx
}

fn click(pos: Pos2) -> Vec<Event> {
    let edge = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), edge(true), edge(false)]
}

fn space() -> Event {
    Event::Key {
        key: Key::Space,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// An outputs table: a name, an expression, then Plot and Save boxes.
struct Outputs {
    ctx: egui::Context,
    columns: Vec<Column>,
    plot: [bool; ROWS],
    save: [bool; ROWS],
    state: TableState,
}

impl Outputs {
    fn new() -> Self {
        Self {
            ctx: context(),
            columns: Vec::new(),
            plot: [true, false, true, false],
            save: [false, false, true, true],
            state: TableState::default(),
        }
    }

    /// One frame over `events`, with the page applying what the table
    /// reported the way a page does: one cell, or the whole column.
    fn frame(&mut self, events: Vec<Event>) -> (TableResponse, Geometry) {
        let count = |column: &[bool; ROWS]| column.iter().filter(|on| **on).count();
        self.columns = vec![
            Column::name("Name", 120.0),
            Column::name("Expression", 200.0),
            Column::words("Plot", 64.0).checks(CheckState::of(count(&self.plot), ROWS)),
            Column::number("Save", 64.0).checks(CheckState::of(count(&self.save), ROWS)),
        ];
        let (plot, save) = (self.plot, self.save);
        let mut response = TableResponse::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, HEIGHT))),
            events,
            ..Default::default()
        };
        let (_, geometry) = pass(&self.ctx, input, |ui| {
            response = DataTable::new("outputs", &self.columns, ROWS)
                .state(&mut self.state)
                .cell_selection()
                .show(ui, |row| {
                    vec![
                        Cell::text(format!("out{row}")),
                        Cell::code(format!("V(n{row})")),
                        Cell::empty().check(plot[row]),
                        Cell::empty().check(save[row]),
                    ]
                });
        });
        if let (Some((row, on)), Some(column)) = (response.checked, response.checked_column) {
            match column {
                PLOT => self.plot[row] = on,
                SAVE => self.save[row] = on,
                other => panic!("column {other} holds no box"),
            }
        }
        if let Some((column, on)) = response.checked_all {
            match column {
                PLOT => self.plot = [on; ROWS],
                SAVE => self.save = [on; ROWS],
                other => panic!("column {other} has no head box"),
            }
        }
        (response, geometry)
    }

    /// A click at the centre of the probe named `name`, and the frame after.
    fn press(&mut self, name: &str) -> TableResponse {
        let (_, geometry) = self.frame(Vec::new());
        let at = geometry
            .one(name)
            .unwrap_or_else(|| panic!("{name} is painted"))
            .center();
        let (response, _) = self.frame(click(at));
        let _ = self.frame(Vec::new());
        response
    }
}

#[test]
fn a_box_reports_its_own_row_and_column_and_no_other() {
    let mut table = Outputs::new();
    let response = table.press(&format!("table.check.1.{SAVE}"));
    assert_eq!(response.checked, Some((1, true)), "Save on row 1 ticks");
    assert_eq!(response.checked_column, Some(SAVE));
    assert_eq!(response.clicked, None, "the box is not the row");
    assert_eq!(table.save, [false, true, true, true]);
    assert_eq!(table.plot, [true, false, true, false], "Plot is untouched");

    let response = table.press(&format!("table.check.2.{PLOT}"));
    assert_eq!(response.checked, Some((2, false)), "Plot on row 2 clears");
    assert_eq!(response.checked_column, Some(PLOT));
    assert_eq!(table.plot, [true, false, false, false]);
    assert_eq!(table.save, [false, true, true, true], "Save is untouched");
}

#[test]
fn space_ticks_the_box_in_the_selected_cell() {
    let mut table = Outputs::new();
    let (_, geometry) = table.frame(Vec::new());
    let line = geometry.one("table.line.3").expect("row 3 is drawn");
    let expression = geometry
        .one("table.cell.1")
        .expect("the Expression column is drawn");
    // Select row 3's expression, whose cell holds no box, then step right
    // onto its Plot cell: a box alone answers a press itself.
    let _ = table.frame(click(Pos2::new(expression.center().x, line.center().y)));
    let _ = table.frame(Vec::new());
    let _ = table.frame(vec![Event::Key {
        key: Key::ArrowRight,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]);
    assert_eq!(table.state.selected_column(), Some(PLOT));
    let (response, _) = table.frame(vec![space()]);
    assert_eq!(response.checked, Some((3, true)));
    assert_eq!(
        response.checked_column,
        Some(PLOT),
        "the selected cell's box"
    );
    assert_eq!(table.plot, [true, false, true, true]);
    assert_eq!(table.save, [false, false, true, true]);
}

#[test]
fn the_head_box_sets_a_mixed_column_then_clears_it() {
    let mut table = Outputs::new();
    let head = format!("table.head-box.{PLOT}");
    let response = table.press(&head);
    assert_eq!(
        response.checked_all,
        Some((PLOT, true)),
        "mixed: set them all"
    );
    assert_eq!(table.plot, [true; ROWS]);
    assert_eq!(response.checked, None, "no single row reported");

    let response = table.press(&head);
    assert_eq!(response.checked_all, Some((PLOT, false)), "all on: clear");
    assert_eq!(table.plot, [false; ROWS]);
    assert_eq!(table.save, [false, false, true, true], "Save is untouched");
    assert_eq!(table.state.sort, None, "the box does not sort the column");
}
