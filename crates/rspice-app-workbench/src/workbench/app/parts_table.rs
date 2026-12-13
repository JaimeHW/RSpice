//! The parts table: the parts a list shows, each with its name, what it is,
//! the section it is written in and the ratings its card states. The Models
//! page and Choose model… draw their parts with it, from the parts index.
//!
//! With nothing typed the parts stand in lookup order, under a band for each
//! source when there is more than one; those of the library folders, which a
//! run does not look in, stand after them, a band to each file. What a search finds stands best
//! first, as the Component shelf lists it, and bands would break that order
//! up by file: a column names each part's source instead. A column the
//! reader sorts by comes before either order.

use std::sync::Arc;

use std::sync::atomic::{AtomicU64, Ordering};

use egui::Ui;

use rspice_app_state::workbench::app_state::parts_index::{
    Catalog, DeviceClass, PartQuery, PartRow, SourceKey, rating_heads,
};

use crate::workbench::app_state::Model;

use crate::ui::widgets::table::{
    Cell, Column, DataTable, Group, RowKey, Sort, SortKey, TableResponse, TableState, Tone,
    fitted_standard_width,
};

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Times this thread worked out a list of parts.
    pub static PARTS_LISTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The parts a list shows, with what the table draws of them all. It is worked out when the index or what the list asks of it
/// changes and kept between frames: a foundry's kit runs to tens of
/// thousands of parts, and a frame that changes nothing reads only the rows
/// in view.
#[derive(Debug)]
pub struct PartsList {
    index: Arc<Catalog>,
    /// Apart from every other list's.
    revision: u64,
    /// Each row's place in the index.
    places: Vec<usize>,
    keys: Vec<RowKey>,
    /// A band over each source's parts, when there is more than one source
    /// and nothing is typed.
    groups: Vec<Group>,
    /// A search found the rows, best first.
    found: bool,
    /// Whether a column names each row's source: the rows a search found
    /// come from more than one.
    sources: bool,
    /// The rating columns some row fills, each with its longest value: a
    /// foundry's MOSFETs state no power ratings.
    ratings: Vec<(&'static str, String)>,
    /// Whether some row is written in a section.
    sections: bool,
    /// Whether the design uses some row.
    used: bool,
}

impl PartsList {
    /// The parts of `scope` that `query` finds among those `keep` keeps,
    /// with the rating columns of `class`.
    pub fn new(
        index: &Arc<Catalog>,
        scope: &SourceKey,
        query: &PartQuery,
        class: Option<DeviceClass>,
        keep: impl Fn(&PartRow) -> bool,
    ) -> Self {
        static LISTS: AtomicU64 = AtomicU64::new(0);
        #[cfg(any(test, feature = "test-support"))]
        PARTS_LISTED.with(|listed| listed.set(listed.get() + 1));
        let places = index
            .find(scope, query, |part| {
                class.is_none_or(|class| part.class == class) && keep(part)
            })
            .into_iter()
            .map(|found| found.place)
            .collect::<Vec<_>>();
        let rows = || places.iter().filter_map(|place| index.at(*place));
        let found = !query.is_empty();
        let sources = found
            && rows()
                .zip(rows().skip(1))
                .any(|(part, next)| part.source != next.source);
        let mut groups = Vec::new();
        let mut last = None;
        for (row, part) in rows().enumerate().filter(|_| !found) {
            let of = (&part.source, &part.source_name);
            if last != Some(of) {
                last = Some(of);
                groups.push(Group::new(band(index, part), row));
            }
        }
        if groups.len() < 2 {
            groups.clear();
        }
        let ratings = rating_heads(class)
            .iter()
            .filter_map(|head| {
                let stated = rows().filter_map(|part| part.rating(head));
                let longest = stated
                    .map(|rating| rating.shown())
                    .max_by_key(|shown| shown.chars().count())?;
                Some((*head, longest))
            })
            .collect();
        Self {
            keys: rows().map(|part| RowKey::Text(part.key.clone())).collect(),
            sections: rows().any(|part| part.section.is_some()),
            used: rows().any(|part| !part.used_by.is_empty()),
            groups,
            ratings,
            index: Arc::clone(index),
            revision: LISTS.fetch_add(1, Ordering::Relaxed),
            places,
            found,
            sources,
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
        let place = self.index.place(key)?;
        self.places.iter().position(|listed| *listed == place)
    }
}

/// The band over the parts of `part`'s file: its place in the order a run
/// looks a name up in, or the library folder it is in, by the name the
/// navigator lists it under.
fn band(index: &Catalog, part: &PartRow) -> String {
    let name = &part.source_name;
    let source = index.source(&part.source);
    match (&part.in_folder, source.and_then(|source| source.order)) {
        (Some(file), _) => {
            let folder = index.source(&SourceKey::Folder(file.folder.clone()));
            let folder = folder.map_or_else(
                || file.folder.display().to_string(),
                |folder| folder.name.clone(),
            );
            format!("{name}, in the library folder {folder}")
        }
        (None, Some(order)) => format!("{order}. {name}"),
        (None, None) => name.clone(),
    }
}

/// Keep the library folders read for the list of parts `list`, which is
/// drawn this frame: look at them again as it opens, and at a folder new in
/// Preferences at once. What a worker reads is drawn as it comes.
pub fn keep_library_folders_read(ctx: &egui::Context, model: &Model, list: &'static str) {
    let frame = ctx.cumulative_frame_nr();
    let drawn = egui::Id::new((list, "library folders read"));
    let opened = ctx.data_mut(|data| {
        let last = data.get_temp::<u64>(drawn);
        data.insert_temp(drawn, frame);
        last.is_none_or(|last| last + 1 < frame)
    });
    let ctx = ctx.clone();
    model.read_library_folders(opened, move || ctx.request_repaint());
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
        let narrow = width < crate::workbench::layout::LayoutSpec::PARTS_NARROW;
        let sources = shown.sources;
        let mut columns = vec![
            Column::name("Name", 120.0),
            Column::reading("What it is", 160.0),
        ];
        if sources {
            columns.push(Column::name("Source", 90.0));
        }
        if sections && !narrow {
            columns.push(Column::name("Section", 70.0));
        }
        for (head, longest) in ratings.iter().filter(|_| !narrow) {
            let whole = fitted_standard_width(ui, head, [&Cell::number(longest)]);
            columns.push(Column::number(*head, whole.max(64.0)));
        }
        if used && !narrow {
            columns.push(
                Column::number("Used", 48.0).tooltip("How many of the design's parts use it"),
            );
        }
        let listed_again = keep_columns(ui.ctx(), self.id, &columns, shown.revision, state);
        if let Some(selected) = self.selected
            && state
                .selected_row()
                .and_then(|row| shown.get(row))
                .map(|part| part.key.as_str())
                != Some(selected)
            && let Some(row) = shown.row_of(selected)
        {
            state.select(row, Some(RowKey::Text(selected.to_owned())));
        }
        let unsaved = self.unsaved;
        DataTable::new(self.id, &columns, shown.len())
            .state(state)
            .keys(&shown.keys)
            .groups(&shown.groups)
            .standard_rows()
            .revision(shown.revision)
            .from_the_top(listed_again && shown.found)
            .max_height(ui.available_height())
            .show(ui, |index| {
                let Some(part) = shown.get(index) else {
                    return Vec::new();
                };
                // A part placed from the Component shelf goes by its name in
                // words, as the shelf names it; a card by its name in code.
                let mut name = if part.named_in_words() {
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
                // A toned cell sorts as a status; these two sort as words.
                let words = |text: &str| SortKey::Text(text.to_owned());
                let mut cells = vec![
                    name.sort_by(words(&part.name)),
                    kind.sort_by(words(&part.kind)),
                ];
                if sources {
                    let source = Cell::text(&part.source_name).secondary();
                    cells.push(if part.in_folder.is_some() {
                        source.suffix("library folder")
                    } else {
                        source
                    });
                }
                if sections && !narrow {
                    cells.push(
                        part.section
                            .as_deref()
                            .map_or_else(Cell::absent, |section| Cell::code(section).secondary()),
                    );
                }
                for (head, _) in ratings.iter().filter(|_| !narrow) {
                    cells.push(part.rating(head).map_or_else(Cell::absent, |rating| {
                        Cell::number(rating.shown()).sort_by(SortKey::Number(rating.value))
                    }));
                }
                if used && !narrow {
                    cells.push(match part.used_by.len() {
                        0 => Cell::absent(),
                        used => {
                            Cell::number(used.to_string()).sort_by(SortKey::Number(used as f64))
                        }
                    });
                }
                if !part.runs {
                    cells = cells.into_iter().map(Cell::dimmed).collect();
                }
                cells
            })
    }
}

/// Keep the column sorted by and the widths dragged on the columns they
/// were given, as the list's rows bring columns in and take them away.
/// Returns whether the table draws another list than it last did.
fn keep_columns(
    ctx: &egui::Context,
    id: &str,
    columns: &[Column],
    revision: u64,
    state: &mut TableState,
) -> bool {
    let heads = columns
        .iter()
        .map(|column| column.head().to_owned())
        .collect::<Vec<_>>();
    let drawn = egui::Id::new((id, "drawn last"));
    let last = ctx.data_mut(|data| {
        let last = data.get_temp::<Arc<(u64, Vec<String>)>>(drawn);
        if last
            .as_ref()
            .is_none_or(|last| last.0 != revision || last.1 != heads)
        {
            data.insert_temp(drawn, Arc::new((revision, heads.clone())));
        }
        last
    });
    let Some(last) = last else {
        return true;
    };
    if last.1 != heads {
        let moved = |column: usize| {
            let head = last.1.get(column)?;
            heads.iter().position(|now| now == head)
        };
        state.sort = state.sort.and_then(|sort| {
            Some(Sort {
                column: moved(sort.column)?,
                ..sort
            })
        });
        state.widths = std::mem::take(&mut state.widths)
            .into_iter()
            .filter_map(|(column, width)| Some((moved(column)?, width)))
            .collect();
    }
    last.0 != revision
}
