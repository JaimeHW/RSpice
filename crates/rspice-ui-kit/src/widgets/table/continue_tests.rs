//! A table that continues another: no head of its own, and its columns at
//! the first table's x positions whatever its own rows would ask for.

use egui::{Pos2, Rect, vec2};

use super::*;
use crate::probe::{Geometry, pass};

const WIDTH: f32 = 900.0;
const HEIGHT: f32 = 700.0;

fn columns() -> Vec<Column> {
    vec![
        Column::name("Row", 120.0),
        Column::name("Values", 160.0),
        Column::number("slow_hot", 92.0),
        Column::number("fast_cold", 92.0),
    ]
}

/// The axes over the points, the axes with a sized column and enough rows to
/// scroll, the points with rows of their own words and no state.
fn draw(ctx: &egui::Context, axes: &mut TableState) -> Geometry {
    let columns = columns();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, HEIGHT))),
        ..Default::default()
    };
    pass(ctx, input, |ui| {
        let _ = DataTable::new("axes", &columns, 40)
            .state(axes)
            .max_height(300.0)
            .show(ui, |row| {
                vec![
                    Cell::text(format!("axis {row}")),
                    Cell::code("-40, 27, 125"),
                    Cell::number("125"),
                    Cell::number("-40"),
                ]
            });
        let _ = DataTable::new("points", &columns, 3)
            .continues("axes")
            .show(ui, |row| {
                vec![
                    Cell::text(format!("point {row} with a much longer name")),
                    Cell::code("SS, 0.9 V, 125 °C"),
                    Cell::number("1"),
                    Cell::number("0"),
                ]
            });
    })
    .1
}

#[test]
fn a_continued_table_stands_its_columns_on_the_first_tables() {
    let ctx = egui::Context::default();
    crate::Theme::default().apply(&ctx);
    let mut axes = TableState::default();
    // The reader sized the Values column in the axes table.
    let _ = axes.widths.insert(1, 260.0);
    let _ = draw(&ctx, &mut axes);
    let geometry = draw(&ctx, &mut axes);
    assert_eq!(
        geometry.all("table.head").len(),
        1,
        "only the first table draws a head"
    );
    let first_rows = geometry
        .all("table.line.0")
        .first()
        .copied()
        .expect("the axes draw their first row");
    let points_top = geometry
        .all("table.line.0")
        .last()
        .copied()
        .expect("the points draw their first row")
        .top();
    assert!(
        points_top > first_rows.top(),
        "the points stand under the axes"
    );
    for column in 0..columns().len() {
        let cells = geometry.all(&format!("table.cell.{column}"));
        let (axes_cells, point_cells): (Vec<Rect>, Vec<Rect>) = cells
            .into_iter()
            .partition(|cell| cell.top() < points_top - 0.5);
        assert!(
            !axes_cells.is_empty() && !point_cells.is_empty(),
            "column {column}"
        );
        for cell in &point_cells {
            assert_eq!(
                (cell.left(), cell.right()),
                (axes_cells[0].left(), axes_cells[0].right()),
                "column {column} stands at the axes table's x positions"
            );
        }
    }
    let values = geometry.all("table.cell.1");
    assert!(
        (values[0].width() - 260.0).abs() < 0.5,
        "the sized column keeps the reader's width in both blocks: {}",
        values[0].width()
    );
}
