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
    fitted_standard_width, group_band_width, scroll_room,
};

/// The columns of `heads` some row of `rows` states, each with its longest
/// value as the table shows it.
fn rating_columns<'a>(
    heads: &[&'static str],
    rows: impl Iterator<Item = &'a PartRow> + Clone,
) -> Vec<(&'static str, String)> {
    heads
        .iter()
        .filter_map(|head| {
            let longest = (rows.clone())
                .filter_map(|part| part.rating(head))
                .map(|rating| rating.shown())
                .max_by_key(|shown| shown.chars().count())?;
            Some((*head, longest))
        })
        .collect()
}

/// A revision apart from every other list's.
fn next_revision() -> u64 {
    static LISTS: AtomicU64 = AtomicU64::new(0);
    LISTS.fetch_add(1, Ordering::Relaxed)
}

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
    /// Whether some row is a named device, whose maker a column says.
    makers: bool,
    /// Whether some row is written in a section.
    sections: bool,
    /// Whether the design uses some row.
    used: bool,
    /// The rows the table's widths are measured from: in each column of
    /// words, every row whose words could stand widest.
    widest: Vec<usize>,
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
        let ratings = rating_columns(rating_heads(class), rows());
        Self {
            widest: widest_rows(rows()),
            keys: rows().map(|part| RowKey::Text(part.key.clone())).collect(),
            makers: rows().any(|part| part.record.is_some()),
            sections: rows().any(|part| part.section.is_some()),
            used: rows().any(|part| !part.used_by.is_empty()),
            groups,
            ratings,
            index: Arc::clone(index),
            revision: next_revision(),
            places,
            found,
            sources,
        }
    }

    /// The list with the rating columns of the one type every row is of,
    /// where they are all of one: Choose model lists only the parts its
    /// component takes, so it has their columns without a type chosen.
    #[must_use]
    pub fn rated_by_type(mut self) -> Self {
        let rows = || self.places.iter().filter_map(|place| self.index.at(*place));
        let mut classes = rows().map(|part| part.class);
        let first = classes.next();
        if first.is_some() && classes.all(|class| Some(class) == first) {
            self.ratings = rating_columns(rating_heads(first), rows());
        }
        self
    }

    /// Whether the list was worked out from `index`, as it stands.
    pub fn is_of(&self, index: &Arc<Catalog>) -> bool {
        Arc::ptr_eq(&self.index, index)
    }

    /// Read the same rows from `index`, an index of the same parts whose
    /// users alone changed, as an edit to a drawing leaves it, rather than
    /// searching again: false where the rows may differ, as they do under
    /// `scope` Used in this design. Where a row's count of users or its
    /// kind's note changed, the table arranges its rows again.
    pub fn follow(&mut self, index: &Arc<Catalog>, scope: &SourceKey) -> bool {
        if self.is_of(index) {
            return true;
        }
        if *scope == SourceKey::UsedInDesign || !index.lists_as(&self.index) {
            return false;
        }
        let changed =
            self.places
                .iter()
                .any(|place| match (self.index.at(*place), index.at(*place)) {
                    (Some(was), Some(now)) => {
                        was.used_by.len() != now.used_by.len() || was.older.len() != now.older.len()
                    }
                    _ => true,
                });
        self.index = Arc::clone(index);
        if changed {
            self.used = self.places.iter().any(|place| {
                index
                    .at(*place)
                    .is_some_and(|part| !part.used_by.is_empty())
            });
            self.revision = next_revision();
        }
        true
    }

    pub fn len(&self) -> usize {
        self.places.len()
    }

    /// Whether some row shows the design uses it, in a column of its own.
    pub fn shows_used(&self) -> bool {
        self.used
    }

    /// Whether the list shows the part `key` names.
    pub fn holds(&self, key: &str) -> bool {
        self.index
            .place(key)
            .is_some_and(|place| self.places.contains(&place))
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// The part on `row`.
    pub fn get(&self, row: usize) -> Option<&PartRow> {
        self.index.at(*self.places.get(row)?)
    }

    /// How wide the table stands with every column as wide as its values
    /// and its head, and the band over each source's parts whole: what a
    /// page that lays the table beside something else gives it first.
    pub fn width_wanted(&self, ui: &Ui) -> f32 {
        let rows = self
            .widest
            .iter()
            .filter_map(|row| self.get(*row))
            .collect::<Vec<_>>();
        let columns = self
            .shows(false)
            .into_iter()
            .map(|shows| {
                let least = self.least(ui, shows);
                if matches!(shows, Shows::Rating(_) | Shows::Used) {
                    return least;
                }
                let cells = rows
                    .iter()
                    .map(|part| self.cell(part, shows, None))
                    .collect::<Vec<_>>();
                fitted_standard_width(ui, self.head(shows), &cells).max(least)
            })
            .sum::<f32>()
            + scroll_room(ui);
        let ends = self
            .groups
            .iter()
            .skip(1)
            .map(|next| next.first_row)
            .chain([self.len()]);
        self.groups
            .iter()
            .zip(ends)
            .map(|(group, end)| {
                group_band_width(ui, &group.label, Some(end.saturating_sub(group.first_row)))
            })
            .fold(columns, f32::max)
    }

    /// What the table's columns hold, in order: a column with nothing in any
    /// row shown is not drawn, and a narrow table draws its parts' names and
    /// what they are, who makes them, and where they come from where that
    /// varies.
    fn shows(&self, narrow: bool) -> Vec<Shows> {
        let mut shows = vec![Shows::Name, Shows::Kind];
        if self.makers {
            shows.push(Shows::Maker);
        }
        if self.sources {
            shows.push(Shows::Source);
        }
        if !narrow {
            if self.sections {
                shows.push(Shows::Section);
            }
            shows.extend((0..self.ratings.len()).map(Shows::Rating));
            if self.used {
                shows.push(Shows::Used);
            }
        }
        shows
    }

    fn head(&self, shows: Shows) -> &str {
        match shows {
            Shows::Name => "Name",
            Shows::Kind => "What it is",
            Shows::Maker => "Maker",
            Shows::Source => "Source",
            Shows::Section => "Section",
            Shows::Rating(at) => self.ratings[at].0,
            Shows::Used => "Used",
        }
    }

    /// The column's least width, or its width where it is fixed: a rating's
    /// column as wide as its longest value.
    fn least(&self, ui: &Ui, shows: Shows) -> f32 {
        match shows {
            Shows::Name => 120.0,
            Shows::Kind => 160.0,
            Shows::Maker => 90.0,
            Shows::Source => 90.0,
            Shows::Section => 70.0,
            Shows::Rating(at) => {
                let (head, longest) = &self.ratings[at];
                fitted_standard_width(ui, head, [&Cell::number(longest)]).max(64.0)
            }
            Shows::Used => 48.0,
        }
    }

    fn column(&self, ui: &Ui, shows: Shows) -> Column {
        let (head, least) = (self.head(shows), self.least(ui, shows));
        match shows {
            Shows::Name | Shows::Maker | Shows::Source | Shows::Section => {
                Column::name(head, least)
            }
            Shows::Kind => Column::reading(head, least),
            Shows::Rating(_) => Column::number(head, least),
            Shows::Used => {
                Column::number(head, least).tooltip("How many of the design's parts use it")
            }
        }
    }

    /// What `part`'s row shows in the column, the part whose edit waits
    /// with changes not saved being `unsaved`.
    fn cell(&self, part: &PartRow, shows: Shows, unsaved: Option<&str>) -> Cell {
        // A toned cell sorts as a status; the name and what it is sort as
        // words.
        let words = |text: &str| SortKey::Text(text.to_owned());
        let cell = match shows {
            Shows::Name => {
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
                if part.is_undefined() {
                    name = name.toned(Tone::Error);
                }
                name.sort_by(words(&part.name))
            }
            Shows::Kind => {
                let kind = if part.is_undefined() {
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
                kind.sort_by(words(&part.kind))
            }
            Shows::Maker => part.record.map_or_else(Cell::absent, |record| {
                Cell::text(&record.maker).secondary().hint(record.sold_as())
            }),
            Shows::Source => {
                let source = Cell::text(&part.source_name).secondary();
                if part.in_folder.is_some() {
                    source.suffix("library folder")
                } else {
                    source
                }
            }
            Shows::Section => part
                .section
                .as_deref()
                .map_or_else(Cell::absent, |section| Cell::code(section).secondary()),
            Shows::Rating(at) => part
                .rating(self.ratings[at].0)
                .map_or_else(Cell::absent, |rating| {
                    Cell::number(rating.shown()).sort_by(SortKey::Number(rating.value))
                }),
            Shows::Used => match part.used_by.len() {
                0 => Cell::absent(),
                used => Cell::number(used.to_string()).sort_by(SortKey::Number(used as f64)),
            },
        };
        if part.runs { cell } else { cell.dimmed() }
    }

    /// The row of the part `key` names, when the list shows it.
    fn row_of(&self, key: &str) -> Option<usize> {
        let place = self.index.place(key)?;
        self.places.iter().position(|listed| *listed == place)
    }
}

/// What a column of the parts table holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shows {
    Name,
    Kind,
    /// Who makes the named device the row is.
    Maker,
    Source,
    Section,
    /// The rating at this place among the list's.
    Rating(usize),
    Used,
}

/// The rows of `rows` whose words could stand widest in a column of words:
/// for words set in code, whose letters stand equally wide, the longest of
/// those the design runs and of those it does not; for words set in the
/// reading face, each different one. A list of a foundry's kit runs to tens
/// of thousands of parts, and their names are code.
fn widest_rows<'p>(rows: impl Iterator<Item = &'p PartRow>) -> Vec<usize> {
    use std::collections::BTreeMap;
    let mut longest_code = BTreeMap::<(bool, u8), (usize, usize)>::new();
    let mut words = BTreeMap::<(u8, String), usize>::new();
    let mut keep_code = |column: u8, runs: bool, text: &str, row: usize| {
        let chars = text.chars().count();
        let held = longest_code.entry((runs, column)).or_insert((chars, row));
        if chars > held.0 {
            *held = (chars, row);
        }
    };
    for (row, part) in rows.enumerate() {
        if part.named_in_words() {
            let named = format!("{}{}", part.name, if part.runs { "" } else { "\u{1f}" });
            words.entry((0, named)).or_insert(row);
        } else {
            keep_code(0, part.runs, &part.name, row);
        }
        let kind = format!(
            "{}{}{}",
            part.kind,
            if part.older.is_empty() { "" } else { "\u{1f}" },
            if part.runs { "" } else { "\u{1e}" }
        );
        words.entry((1, kind)).or_insert(row);
        let source = format!(
            "{}{}",
            part.source_name,
            if part.in_folder.is_some() {
                "\u{1f}"
            } else {
                ""
            }
        );
        words.entry((2, source)).or_insert(row);
        if let Some(section) = &part.section {
            keep_code(3, part.runs, section, row);
        }
        if let Some(record) = part.record {
            words.entry((4, record.maker.clone())).or_insert(row);
        }
    }
    let mut rows = longest_code
        .into_values()
        .map(|(_, row)| row)
        .chain(words.into_values())
        .collect::<Vec<_>>();
    rows.sort_unstable();
    rows.dedup();
    rows
}

/// The band over the parts of `part`'s file: its place in the order a run
/// looks a name up in, or the library folder it is in, by the name the
/// navigator lists it under.
fn band(index: &Catalog, part: &PartRow) -> String {
    let name = &part.source_name;
    let source = index.source(&part.source);
    match (&part.in_folder, source.and_then(|source| source.order)) {
        (Some(file), _) => format!(
            "{name}, in the library folder {}",
            index.folder_named(&file.folder)
        ),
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
        let shown = self.shown;
        let narrow = width < crate::workbench::layout::LayoutSpec::PARTS_NARROW;
        let shows = shown.shows(narrow);
        let columns = shows
            .iter()
            .map(|shows| shown.column(ui, *shows))
            .collect::<Vec<_>>();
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
                shows
                    .iter()
                    .map(|shows| shown.cell(part, *shows, unsaved))
                    .collect()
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
