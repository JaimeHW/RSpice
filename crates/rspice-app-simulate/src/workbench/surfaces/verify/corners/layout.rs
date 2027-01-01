//! What a table of Corners is drawn from, in either arrangement, kept while
//! the sheet stays as it is.
//!
//! Naming the points reads every one of them, and a column is as wide as its
//! widest cell, so a frame that worked them out again would read the whole
//! sheet, fifteen thousand cells for thirty specifications at five hundred
//! points. They are worked out once for each sheet, arrangement and filter,
//! and a row's cells once it comes into view.

use std::sync::{Arc, OnceLock};

use super::*;
use crate::ui::widgets::table::Group;

/// What a layout is made of: another sheet, arrangement, filter, text size
/// or theme needs another one.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Basis {
    /// The sheet's revision, which no other sheet has.
    revision: u64,
    transposed: bool,
    failing_only: bool,
    pixels_per_point: f32,
    wash: egui::Color32,
}

/// One table of Corners as it lays its rows and columns out.
pub(super) struct Layout {
    /// The points or the specifications it lists, by their place in the
    /// sheet, in the order it lists them.
    pub(super) order: Vec<usize>,
    /// The section band over each run of points.
    pub(super) groups: Vec<Group>,
    /// The head's band rows over the point columns.
    pub(super) bands: Vec<Vec<Span>>,
    pub(super) columns: Vec<Column>,
    pub(super) keys: Vec<RowKey>,
    /// Each listed row's cells, once it has come into view.
    rows: Vec<OnceLock<Vec<Cell>>>,
}

impl Layout {
    fn new(order: Vec<usize>) -> Self {
        Self {
            groups: Vec::new(),
            bands: Vec::new(),
            columns: Vec::new(),
            keys: order
                .iter()
                .map(|place| RowKey::Number(*place as u64))
                .collect(),
            rows: order.iter().map(|_| OnceLock::new()).collect(),
            order,
        }
    }

    /// Row `index`'s cells, which `make` makes when it is first drawn.
    pub(super) fn row(&self, index: usize, make: impl FnOnce() -> Vec<Cell>) -> &[Cell] {
        self.rows[index].get_or_init(make)
    }

    /// How many rows have been drawn.
    #[cfg(test)]
    pub(super) fn rows_made(&self) -> usize {
        self.rows.iter().filter(|row| row.get().is_some()).count()
    }
}

/// What the layout is kept under.
const KEPT: &str = "corners layout";

/// The layout of the sheet at `revision`, a specification a row when
/// `transposed`, else a point a row.
pub(super) fn layout(
    ui: &Ui,
    (sheet, revision): (&Sheet, u64),
    (transposed, failing_only): (bool, bool),
) -> Arc<Layout> {
    let basis = Basis {
        revision,
        transposed,
        failing_only,
        pixels_per_point: ui.ctx().pixels_per_point(),
        wash: failure_wash(&Tokens::get(ui.ctx())),
    };
    kept(ui.ctx(), KEPT, basis, || {
        if transposed {
            of_specifications(ui, sheet, failing_only)
        } else {
            of_points(ui, sheet, failing_only)
        }
    })
}

/// The layout Corners was last drawn from.
#[cfg(test)]
pub(super) fn last_layout(ctx: &egui::Context) -> Option<Arc<Layout>> {
    super::super::kept::last::<Basis, Layout>(ctx, KEPT)
}

/// Specifications down, points across: a point's column is as wide as its
/// head.
fn of_specifications(ui: &Ui, sheet: &Sheet, failing_only: bool) -> Layout {
    let heads = point_heads(sheet);
    let mut layout = Layout::new(shown_specifications(sheet, failing_only));
    layout.columns = vec![
        Column::name("Specification", 160.0),
        Column::number("Limit", 112.0),
    ];
    layout
        .columns
        .extend(sheet.points.iter().zip(&heads.heads).map(|(point, head)| {
            let width = fitted_standard_width(ui, head, []).max(VALUE_COLUMN_MIN_W);
            Column::number(head, width).tooltip(point_detail(point))
        }));
    layout.bands = heads.bands;
    layout
}

/// Points down, specifications across: every column as wide as the widest of
/// its head, its limit and its cells, with no least width, and a last one
/// taking the rest so the table and its head meet both edges.
fn of_points(ui: &Ui, sheet: &Sheet, failing_only: bool) -> Layout {
    let Grouping { order, groups } = grouping(sheet, &shown_points(sheet, failing_only));
    let mut layout = Layout::new(order);
    layout.groups = groups;
    let points = layout
        .order
        .iter()
        .map(|point| &sheet.points[*point])
        .collect::<Vec<_>>();
    let axes = point_axes(sheet);
    let mut columns = vec![Column::words("", MARK_COLUMN_W)];
    if axes.is_empty() {
        let names = points
            .iter()
            .map(|point| Cell::text(point_name(point)))
            .collect::<Vec<_>>();
        let width = fitted_standard_width(ui, "Point", &names);
        columns.push(Column::words("Point", width));
    } else {
        columns.extend(axes.iter().map(|axis| {
            let head = axis_name(axis);
            let cells = points
                .iter()
                .map(|point| coordinate_cell(point, axis))
                .collect::<Vec<_>>();
            let width = fitted_standard_width(ui, &head, &cells);
            match axis {
                PointAxis::Corner | PointAxis::Sections | PointAxis::File { .. } => {
                    Column::words(head, width)
                }
                _ => Column::number(head, width),
            }
        }));
    }
    columns.extend(sheet.rows.iter().map(|row| {
        let limit = limit_text(row);
        // A tone, a meter and words on hover take no room.
        let spelled = |cell: &SheetCell| match cell.value {
            Some(value) => Cell::runs(reading(value, &row.unit)),
            None => value_cell(row, cell),
        };
        let cells = longest_spellings(
            layout
                .order
                .iter()
                .map(|point| spelled(&row.cells[*point]))
                .collect(),
        );
        let width =
            fitted_standard_width(ui, &row.name, &cells).max(fitted_standard_width(ui, &limit, []));
        let column = Column::number(&row.name, width).under(limit);
        match limit_hint(row) {
            Some(hint) => column.tooltip(hint),
            None => column,
        }
    }));
    columns.push(Column::name("", 0.0).unsortable());
    layout.columns = columns;
    layout
}
