//! The details panel's Markers section: a line for each marker, in the order
//! they were placed, so more of them make the list longer and never wider.
//!
//! A line names the marker and the trace it rides, leads with that trace's
//! colour, and reads where the marker stands and the trace there. Its twist
//! opens what every other trace of the pane reads at that X, a line each. A
//! vertical marker rides no trace and has no value of its own, so it starts
//! open. A marker whose search finds nothing says so in place of its values.
//!
//! Once the reader picks a base, or places a delta marker, a line under each
//! value says how far it is from the base's.

use egui::Ui;
use rspice_ui_kit::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, RowKey, TABLE_EDGE_INSET, TableState, TextRun,
    fitted_width,
};

use super::{
    LEAD_COLUMNS, SWATCH_W, VALUE_LEAST, XDraft, answer_entry, name_room, place_of, reading_cell,
    reading_menu, swatch_cell,
};
use crate::session::{MarkerSelector, ReadingColumnId, ResultViewerState};
use crate::waves::anchor_key;
use crate::waves::cursor_table::CursorTable;
use crate::waves::dock::{MarkerActions, ReadoutInput};
use crate::waves::readout::{READOUT_ABSENT, TableRow};

const DELTA: &str = "\u{394}";

/// The list as it is drawn: what the markers read, and what each line and
/// column holds of it.
#[derive(Debug)]
pub(super) struct Listed {
    table: CursorTable,
    markers: Vec<Marker>,
    x_width: f32,
    value_width: f32,
}

#[derive(Debug)]
struct Marker {
    selector: MarkerSelector,
    /// Its place among the table's columns.
    reading: usize,
    /// The colour of the trace it rides.
    color: Option<egui::Color32>,
    /// The rows its twist opens, by their place among the table's trace
    /// rows: every trace but the one it rides.
    others: Vec<usize>,
    /// The cell of a row that holds its difference from the base.
    difference: Option<usize>,
}

/// One line of the list, by the place of its marker, and of its trace's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Marker(usize),
    Difference(usize),
    Trace(usize, usize),
    TraceDifference(usize, usize),
}

/// The section's heading, which names the base the differences are from.
pub(super) fn title(base: Option<ReadingColumnId>, bases: &[(ReadingColumnId, String)]) -> String {
    match bases.iter().find(|(id, _)| Some(*id) == base) {
        Some((_, name)) => format!("Markers \u{b7} {DELTA} from {name}"),
        None => "Markers".to_owned(),
    }
}

/// What the list shows of `table`, read of the pane of the source's model
/// `subject`, with differences where the reader picked the table's `base`.
pub(super) fn lay_out(
    ui: &Ui,
    source: ReadoutInput<'_>,
    (subject, base): (usize, Option<ReadingColumnId>),
    table: CursorTable,
) -> Listed {
    let compared = base.is_some_and(|base| place_of(&table, base).is_some());
    let markers: Vec<Marker> = table
        .columns
        .iter()
        .enumerate()
        .filter_map(|(reading, column)| {
            let ReadingColumnId::Marker(selector) = column.id else {
                return None;
            };
            let model = &source.models[column.model];
            let rides = column.anchor.as_ref().filter(|_| column.point);
            let rides = rides.and_then(|anchor| {
                model
                    .traces
                    .iter()
                    .position(|trace| !trace.overlay && anchor_key(model, trace) == *anchor)
            });
            // A trace that turns back on itself has a row for each branch,
            // and the marker's own line reads one of them.
            let own = rides.filter(|_| column.model == subject).filter(|own| {
                table
                    .trace_rows()
                    .filter(|(trace, _)| *trace == Some(*own))
                    .count()
                    == 1
            });
            let others = match &column.x {
                Ok(_) => table
                    .trace_rows()
                    .enumerate()
                    .filter(|(_, (trace, _))| own.is_none() || *trace != own)
                    .map(|(row, _)| row)
                    .collect(),
                Err(_) => Vec::new(),
            };
            Some(Marker {
                selector,
                reading,
                color: rides.map(|trace| model.traces[trace].color),
                others,
                difference: table.difference_cell(reading).filter(|_| compared),
            })
        })
        .collect();

    // Wide enough for every line, open or not, so that opening one moves no
    // column.
    let cells = |marker: &Marker| {
        let found = table.columns[marker.reading].x.is_ok();
        found
            .then_some(marker.reading)
            .into_iter()
            .chain(marker.difference)
    };
    let placed: Vec<Cell> = markers
        .iter()
        .flat_map(cells)
        .map(|cell| reading_cell(&table.x_cells[cell]))
        .collect();
    let rows = || {
        let traces = table.trace_rows().map(|(_, row)| row);
        table.points().into_iter().chain(traces)
    };
    let values: Vec<Cell> = markers
        .iter()
        .flat_map(cells)
        .flat_map(|cell| rows().map(move |row| reading_cell(&row.cells[cell])))
        .collect();
    let x_width = fitted_width(ui, &table.x_label, &placed).max(VALUE_LEAST);
    let value_width = fitted_width(ui, "Value", &values).max(VALUE_LEAST);
    Listed {
        table,
        markers,
        x_width,
        value_width,
    }
}

impl Listed {
    /// Whether the marker at `place` starts open: it has nothing to say
    /// closed.
    fn starts_open(&self, place: usize) -> bool {
        !self.table.columns[self.markers[place].reading].point
    }

    fn lines(&self, folded: &[MarkerSelector]) -> Vec<Line> {
        let rows: Vec<&TableRow> = self.table.trace_rows().map(|(_, row)| row).collect();
        let mut lines = Vec::new();
        for (place, marker) in self.markers.iter().enumerate() {
            lines.push(Line::Marker(place));
            if marker.difference.is_some() {
                lines.push(Line::Difference(place));
            }
            if self.starts_open(place) == folded.contains(&marker.selector) {
                continue;
            }
            for &row in &marker.others {
                lines.push(Line::Trace(place, row));
                // A logic level has no difference.
                if marker
                    .difference
                    .is_some_and(|cell| rows[row].cells[cell] != READOUT_ABSENT)
                {
                    lines.push(Line::TraceDifference(place, row));
                }
            }
        }
        lines
    }

    fn marker_cells(&self, place: usize, open: bool) -> Vec<Cell> {
        let table = &self.table;
        let marker = &self.markers[place];
        let column = &table.columns[marker.reading];
        let name = Cell::runs(vec![
            TextRun::Value(column.label.clone()),
            TextRun::Muted(format!("  {}", column.reads)),
        ])
        .hint(&column.hover);
        let name = if marker.others.is_empty() {
            name.leaf()
        } else {
            name.twist(open)
        };
        let tab = marker.color.map_or_else(Cell::empty, swatch_cell);
        let (x, value) = match &column.x {
            Ok(_) => (
                Cell::quantity(&table.x_cells[marker.reading])
                    .editable()
                    .hint("Click to type where it stands; right-click for its menu"),
                table
                    .points()
                    .filter(|_| column.point)
                    .map_or_else(Cell::empty, |row| reading_cell(&row.cells[marker.reading])),
            ),
            Err(why) => (Cell::text(why).secondary().over_next(1), Cell::empty()),
        };
        vec![tab, name, x, value]
    }

    /// How far a value is from the base's: `row`'s, or the marker's own,
    /// whose line says how far apart the two stand too.
    fn difference_cells(&self, place: usize, row: Option<&TableRow>) -> Vec<Cell> {
        let table = &self.table;
        let Some(cell) = self.markers[place].difference else {
            return vec![Cell::empty(); 4];
        };
        let name = Cell::text(DELTA).secondary().leaf();
        let own = table.points().filter(|_| row.is_none());
        let value = row
            .or(own)
            .map_or_else(Cell::empty, |row| self.difference(row, cell));
        if row.is_some() {
            return vec![Cell::empty(), name.indent(1), Cell::empty(), value];
        }
        let x = reading_cell(&table.x_cells[cell]).secondary();
        let x = match &table.reciprocal {
            Some(reciprocal) => x.hint(reciprocal),
            None => x,
        };
        vec![Cell::empty(), name, x, value]
    }

    /// The difference in `row`'s `cell`, and on hover the slope two readings
    /// have between them.
    fn difference(&self, row: &TableRow, cell: usize) -> Cell {
        let value = reading_cell(&row.cells[cell]).secondary();
        let slope = row.cells.last().filter(|_| self.table.pair);
        match slope.filter(|slope| *slope != READOUT_ABSENT) {
            Some(slope) => value.hint(format!("Slope {slope}")),
            None => value,
        }
    }
}

pub(super) fn show(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    listed: &Listed,
    requests: &mut MarkerActions,
) {
    const ID: &str = "rspice.results.marker-list";
    let table = &listed.table;
    let rows: Vec<&TableRow> = table.trace_rows().map(|(_, row)| row).collect();
    let lines = listed.lines(&state.folded_markers);
    let keys: Vec<RowKey> = lines
        .iter()
        .map(|line| {
            let of = |place: usize| listed.markers[place].selector;
            RowKey::Text(match *line {
                Line::Marker(place) => format!("{:?}", of(place)),
                Line::Difference(place) => format!("{:?} {DELTA}", of(place)),
                Line::Trace(place, row) => format!("{:?} {row}", of(place)),
                Line::TraceDifference(place, row) => format!("{:?} {row} {DELTA}", of(place)),
            })
        })
        .collect();

    // The last column keeps the table's edge inset past its values.
    let value_width = listed.value_width + TABLE_EDGE_INSET - CELL_PAD;
    let columns = [
        Column::words("", SWATCH_W).unsortable(),
        Column::words("Marker", name_room(ui, listed.x_width + value_width)).unsortable(),
        Column::number(&table.x_label, listed.x_width).unsortable(),
        Column::number("Value", value_width).unsortable(),
    ];
    let state_id = egui::Id::new(ID);
    let mut table_state = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let mut draft = XDraft::held(ui, ID, table);
    let refusal = draft.as_ref().and_then(XDraft::refusal);
    let editor = draft.as_mut().and_then(|draft| {
        let reading = place_of(table, draft.column)?;
        let row = lines.iter().position(
            |line| matches!(line, Line::Marker(place) if listed.markers[*place].reading == reading),
        )?;
        Some(CellEditor {
            row,
            column: LEAD_COLUMNS,
            text: &mut draft.text,
            focus: std::mem::take(&mut draft.focus),
        })
    });
    let is_open = |place: usize| {
        listed.starts_open(place)
            != state
                .folded_markers
                .contains(&listed.markers[place].selector)
    };
    let response = DataTable::new(ID, &columns, lines.len())
        .state(&mut table_state)
        .keys(&keys)
        .freeze(LEAD_COLUMNS)
        .editing(editor)
        .editor_refusal(refusal.as_deref())
        .show(ui, |line| match lines[line] {
            Line::Marker(place) => listed.marker_cells(place, is_open(place)),
            Line::Difference(place) => listed.difference_cells(place, None),
            Line::Trace(place, row) => {
                let (row, reading) = (rows[row], listed.markers[place].reading);
                vec![
                    swatch_cell(row.swatch),
                    Cell::text(&row.name).secondary().indent(1).leaf(),
                    Cell::empty(),
                    reading_cell(&row.cells[reading]),
                ]
            }
            Line::TraceDifference(place, row) => listed.difference_cells(place, Some(rows[row])),
        });
    ui.data_mut(|data| data.insert_temp(state_id, table_state));

    let marker_at = |line: usize| match lines.get(line)? {
        Line::Marker(place) => Some(*place),
        _ => None,
    };
    // A click on a marker's line opens or closes it, as its twist does.
    let turned = match response.expand {
        Some((line, open)) => marker_at(line).filter(|place| is_open(*place) != open),
        None => response
            .clicked
            .filter(|_| response.edit.is_none() && response.edited.is_none())
            .and_then(marker_at),
    }
    .filter(|place| !listed.markers[*place].others.is_empty());
    if let Some(place) = turned {
        let selector = listed.markers[place].selector;
        let folded = &mut state.folded_markers;
        match folded.iter().position(|held| *held == selector) {
            Some(held) => {
                folded.remove(held);
            }
            None => folded.push(selector),
        }
    }

    let opened = response
        .edit
        .and_then(|(line, _)| Some(listed.markers[marker_at(line)?].reading));
    answer_entry(
        state,
        source,
        table,
        (&response, opened),
        &mut draft,
        requests,
    );
    XDraft::keep(ui, ID, draft);
    let asked = response.context_menu.and_then(|asked| {
        let place = match *lines.get(asked.cell.row)? {
            Line::Marker(place)
            | Line::Difference(place)
            | Line::Trace(place, _)
            | Line::TraceDifference(place, _) => place,
        };
        Some((listed.markers[place].reading, asked.position))
    });
    reading_menu(ui, ID, state, source, table, asked, requests);
}
