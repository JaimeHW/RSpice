//! The parts table: the parts a list shows, each with its name, what it is,
//! the section it is written in and the ratings its card states, grouped by
//! source in lookup order when it shows more than one. The Models page and
//! Choose model… draw their parts with it, from the parts index.

use egui::Ui;

use rspice_app_state::workbench::app_state::parts_index::{
    Catalog, DeviceClass, PartRow, rating_heads,
};

use crate::ui::widgets::table::{
    Cell, Column, DataTable, Group, RowKey, TableResponse, TableState, Tone,
};

/// Narrower than this, the table shows only each part's name and what it is.
const NARROW: f32 = 560.0;

/// One drawing of the parts table.
pub struct PartsTable<'a> {
    /// The table's identity, which keeps its column widths.
    pub id: &'a str,
    pub index: &'a Catalog,
    /// The parts shown, in lookup order.
    pub shown: &'a [&'a PartRow],
    /// The type the list is narrowed to, which picks the rating columns.
    pub class: Option<DeviceClass>,
    /// The part whose edit waits with changes not saved, by its key.
    pub unsaved: Option<&'a str>,
    /// The part in hand, by its key.
    pub selected: Option<&'a str>,
}

impl PartsTable<'_> {
    /// Draw the table in `width`, with `state` holding its rows' selection.
    pub fn show(self, ui: &mut Ui, state: &mut TableState, width: f32) -> TableResponse {
        let shown = self.shown;
        let several = shown.iter().any(|part| part.source != shown[0].source);
        let sections = shown.iter().any(|part| part.section.is_some());
        // A column with nothing in any row shown is not drawn: a foundry's
        // MOSFETs state no power ratings, and parts no design uses no count.
        let ratings = rating_heads(self.class)
            .iter()
            .copied()
            .filter(|head| {
                shown
                    .iter()
                    .any(|part| part.ratings.iter().any(|(rating, _)| rating == head))
            })
            .collect::<Vec<_>>();
        let used = shown.iter().any(|part| !part.used_by.is_empty());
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
        let keys = shown
            .iter()
            .map(|part| RowKey::Text(part.key.clone()))
            .collect::<Vec<_>>();
        let mut groups = Vec::new();
        if several {
            let mut last = None;
            for (index, part) in shown.iter().enumerate() {
                if last != Some(&part.source) {
                    last = Some(&part.source);
                    let order = self
                        .index
                        .source(&part.source)
                        .and_then(|source| source.order)
                        .map_or_else(String::new, |order| format!("{order}. "));
                    groups.push(Group::new(format!("{order}{}", part.source_name), index));
                }
            }
        }
        if let Some(selected) = self.selected
            && let Some(row) = shown.iter().position(|part| part.key == selected)
            && state.selected_row() != Some(row)
        {
            state.select(row, Some(RowKey::Text(selected.to_owned())));
        }
        let unsaved = self.unsaved;
        DataTable::new(self.id, &columns, shown.len())
            .state(state)
            .keys(&keys)
            .groups(&groups)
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
