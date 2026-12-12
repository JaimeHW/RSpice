//! The parts table: the parts a list shows, each with its name, what it is,
//! the section it is written in and the ratings its card states, grouped by
//! source in lookup order when it shows more than one. The Models page and
//! Choose model… draw their parts with it, from the parts index.

use std::sync::Arc;

use egui::Ui;

use rspice_app_state::workbench::app_state::parts_index::{
    Catalog, DeviceClass, PartRow, rating_heads,
};

use crate::ui::widgets::table::{
    Cell, Column, DataTable, Group, RowKey, TableResponse, TableState, Tone,
};

/// Narrower than this, the table shows only each part's name and what it is.
const NARROW: f32 = 560.0;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Times this thread worked out a list of parts.
    pub static PARTS_LISTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The parts a list shows, in lookup order, with what the table draws of
/// them all. It is worked out when the index or what the list asks of it
/// changes and kept between frames: a foundry's kit runs to tens of
/// thousands of parts, and a frame that changes nothing reads only the rows
/// in view.
#[derive(Debug)]
pub struct PartsList {
    index: Arc<Catalog>,
    /// Each row's place in the index, ascending.
    places: Vec<usize>,
    keys: Vec<RowKey>,
    /// A band over each source's parts, when there is more than one source.
    groups: Vec<Group>,
    /// The rating columns some row fills: a foundry's MOSFETs state no power
    /// ratings.
    ratings: Vec<&'static str>,
    /// Whether some row is written in a section.
    sections: bool,
    /// Whether the design uses some row.
    used: bool,
}

impl PartsList {
    /// The parts at `places` of `index`, ascending, narrowed to `class`,
    /// which picks the rating columns.
    pub fn new(index: &Arc<Catalog>, class: Option<DeviceClass>, places: Vec<usize>) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        PARTS_LISTED.with(|listed| listed.set(listed.get() + 1));
        let rows = || places.iter().filter_map(|place| index.at(*place));
        let mut groups = Vec::new();
        let mut last = None;
        for (row, part) in rows().enumerate() {
            if last != Some(&part.source) {
                last = Some(&part.source);
                let order = index
                    .source(&part.source)
                    .and_then(|source| source.order)
                    .map_or_else(String::new, |order| format!("{order}. "));
                groups.push(Group::new(format!("{order}{}", part.source_name), row));
            }
        }
        if groups.len() < 2 {
            groups.clear();
        }
        let ratings = rating_heads(class)
            .iter()
            .copied()
            .filter(|head| rows().any(|part| part.ratings.iter().any(|(rating, _)| rating == head)))
            .collect();
        Self {
            keys: rows().map(|part| RowKey::Text(part.key.clone())).collect(),
            sections: rows().any(|part| part.section.is_some()),
            used: rows().any(|part| !part.used_by.is_empty()),
            groups,
            ratings,
            index: Arc::clone(index),
            places,
        }
    }

    /// Whether the list was worked out from `index`, as it stands.
    pub fn is_of(&self, index: &Arc<Catalog>) -> bool {
        Arc::ptr_eq(&self.index, index)
    }

    pub fn len(&self) -> usize {
        self.places.len()
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// The part on `row`.
    pub fn get(&self, row: usize) -> Option<&PartRow> {
        self.index.at(*self.places.get(row)?)
    }

    /// The row of the part `key` names, when the list shows it.
    fn row_of(&self, key: &str) -> Option<usize> {
        self.places.binary_search(&self.index.place(key)?).ok()
    }
}

/// One drawing of the parts table.
pub struct PartsTable<'a> {
    /// The table's identity, which keeps its column widths.
    pub id: &'a str,
    /// The parts shown.
    pub shown: &'a PartsList,
    /// The part whose edit waits with changes not saved, by its key.
    pub unsaved: Option<&'a str>,
    /// The part in hand, by its key.
    pub selected: Option<&'a str>,
}

impl PartsTable<'_> {
    /// Draw the table in `width`, with `state` holding its rows' selection.
    pub fn show(self, ui: &mut Ui, state: &mut TableState, width: f32) -> TableResponse {
        // A column with nothing in any row shown is not drawn.
        let PartsList {
            ratings,
            sections,
            used,
            ..
        } = self.shown;
        let (sections, used, shown) = (*sections, *used, self.shown);
        let narrow = width < NARROW;
        let mut columns = vec![
            Column::name("Name", 120.0),
            Column::reading("What it is", 160.0),
        ];
        if sections && !narrow {
            columns.push(Column::name("Section", 70.0));
        }
        for head in ratings.iter().filter(|_| !narrow) {
            columns.push(Column::number(*head, 64.0));
        }
        if used && !narrow {
            columns.push(
                Column::number("Used", 48.0).tooltip("How many of the design's parts use it"),
            );
        }
        if let Some(selected) = self.selected
            && let Some(row) = shown.row_of(selected)
            && state.selected_row() != Some(row)
        {
            state.select(row, Some(RowKey::Text(selected.to_owned())));
        }
        let unsaved = self.unsaved;
        DataTable::new(self.id, &columns, shown.len())
            .state(state)
            .keys(&shown.keys)
            .groups(&shown.groups)
            .standard_rows()
            .max_height(ui.available_height())
            .show(ui, |index| {
                let Some(part) = shown.get(index) else {
                    return Vec::new();
                };
                // A functional part goes by its name in words, as the
                // Component shelf names it; a card by its name in code.
                let mut name = if part.functional.is_some() {
                    Cell::text(&part.name)
                } else {
                    Cell::code(&part.name)
                };
                if !part.runs {
                    name = name.suffix("not used").dimmed();
                }
                if unsaved == Some(part.key.as_str()) {
                    name = name.unsaved();
                }
                // A name the design gives that no source defines reads in
                // the error colour, as the run would fail on it.
                let kind = if part.is_undefined() {
                    name = name.toned(Tone::Error);
                    Cell::text(&part.kind).toned(Tone::Error)
                } else if part.older.is_empty() {
                    Cell::text(&part.kind).secondary()
                } else {
                    // A functional part the design keeps older text of says
                    // so at the end of what it is.
                    Cell::text(&part.kind)
                        .secondary()
                        .state("Newer model available", None)
                };
                let mut cells = vec![name, kind];
                if sections && !narrow {
                    cells.push(
                        part.section
                            .as_deref()
                            .map_or_else(Cell::absent, |section| Cell::code(section).secondary()),
                    );
                }
                for head in ratings.iter().filter(|_| !narrow) {
                    cells.push(
                        part.ratings
                            .iter()
                            .find(|(rating, _)| rating == head)
                            .map_or_else(Cell::absent, |(_, value)| Cell::quantity(value)),
                    );
                }
                if used && !narrow {
                    cells.push(match part.used_by.len() {
                        0 => Cell::absent(),
                        used => Cell::number(used.to_string()),
                    });
                }
                if !part.runs {
                    cells = cells.into_iter().map(Cell::dimmed).collect();
                }
                cells
            })
    }
}
