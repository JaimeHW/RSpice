//! The list in the Publish window: what goes on the page, with a tick before
//! each entry. It is the list of the page itself, in the page's order.

use std::collections::BTreeSet;

use egui::Ui;
use rspice_app_publish::{Choices, Entry, EntryKind, EntryState, Outline, part_id};

use crate::ui::panels::property_row_height;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::search_field;
use crate::ui::widgets::table::{
    Align, CELL_PAD, Cell, Column, DataTable, RowKey, TABLE_EDGE_INSET, TableState, Tone,
    fitted_plain_width,
};

/// A list with more rows than this has a search field.
const SEARCHED: usize = 16;
/// The fewest rows the list shows before it scrolls.
const LEAST_ROWS: f32 = 6.0;
/// The line around the list, which its height counts.
const OUTLINE: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Entry(usize),
    Part(usize, usize),
    /// On the last version, and not in the project any more.
    Gone(usize),
}

/// What the reader did to the list, and what of it is in view.
#[derive(Debug, Default)]
pub(super) struct List {
    table: TableState,
    /// The entries whose parts show.
    open: BTreeSet<String>,
    search: String,
    rows: Vec<Row>,
    keys: Vec<RowKey>,
    /// How many rows there are without a search. The list keeps its height
    /// while the reader types.
    whole: usize,
    /// The words at the right, once they are measured.
    at_right: Option<AtRight>,
    /// What `rows` was made for.
    made_for: Option<(String, usize)>,
}

/// The words at the right of the rows.
#[derive(Debug)]
struct AtRight {
    /// How wide the list is that they were fitted into.
    list: f32,
    column: f32,
    words: Vec<(String, Say)>,
}

/// What is selected: an entry, and which of its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Selected {
    pub entry: usize,
    pub part: Option<usize>,
}

impl List {
    /// Have the rows made again: the outline changed.
    pub(super) fn outline_changed(&mut self) {
        self.made_for = None;
    }

    fn make_rows(&mut self, outline: &Outline) {
        let wanted = (self.search.trim().to_lowercase(), self.open.len());
        if self.made_for.as_ref() == Some(&wanted) {
            return;
        }
        let query = wanted.0.as_str();
        let is_found = |name: &str| query.is_empty() || name.to_lowercase().contains(query);
        self.rows.clear();
        for (index, entry) in outline.entries.iter().enumerate() {
            let is_named = is_found(&entry.name);
            let has_parts = has_parts(entry);
            let named_part = has_parts
                && !query.is_empty()
                && entry.parts.iter().any(|part| is_found(&part.name));
            if !is_named && !named_part {
                continue;
            }
            self.rows.push(Row::Entry(index));
            if has_parts && (self.open.contains(&entry.id) || named_part) {
                self.rows.extend(
                    (entry.parts.iter().enumerate())
                        .filter(|(_, part)| is_named || is_found(&part.name))
                        .map(|(part, _)| Row::Part(index, part)),
                );
            }
            // What is missing stands with the results, where it was.
            let next = outline.entries.get(index + 1);
            if belongs_to_results(entry) && !next.is_some_and(belongs_to_results) {
                self.push_gone(outline, &is_found);
            }
        }
        if !outline.entries.iter().any(belongs_to_results) {
            self.push_gone(outline, &is_found);
        }
        self.keys = self.rows.iter().map(|row| key(outline, *row)).collect();
        if query.is_empty() {
            self.whole = self.rows.len();
        }
        self.at_right = None;
        self.made_for = Some(wanted);
    }

    fn push_gone(&mut self, outline: &Outline, is_found: &impl Fn(&str) -> bool) {
        self.rows.extend(
            (outline.gone.iter().enumerate())
                .filter(|(_, name)| is_found(name))
                .map(|(index, _)| Row::Gone(index)),
        );
    }

    pub(super) fn selected(&self) -> Option<Selected> {
        match self.rows.get(self.table.selected_row()?)? {
            Row::Entry(entry) => Some(Selected {
                entry: *entry,
                part: None,
            }),
            Row::Part(entry, part) => Some(Selected {
                entry: *entry,
                part: Some(*part),
            }),
            Row::Gone(_) => None,
        }
    }

    /// Select the entry `id`, or its part `part` with the entry open.
    pub(super) fn select(&mut self, outline: &Outline, id: &str, part: Option<&str>) {
        if part.is_some() {
            self.open.insert(id.to_owned());
        }
        self.search.clear();
        self.outline_changed();
        self.make_rows(outline);
        let row = self.rows.iter().position(|row| match row {
            Row::Entry(entry) => part.is_none() && outline.entries[*entry].id == id,
            Row::Part(entry, index) => {
                let entry = &outline.entries[*entry];
                entry.id == id && Some(entry.parts[*index].id.as_str()) == part
            }
            Row::Gone(_) => false,
        });
        if let Some(row) = row {
            self.table.select(row, self.keys.get(row).cloned());
        }
    }

    /// Draw the list, `width` wide and at most `room` tall. Returns whether a
    /// tick changed.
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        width: f32,
        room: f32,
        outline: &Outline,
        choices: &mut Choices,
    ) -> bool {
        self.make_rows(outline);
        let t = Tokens::get(ui.ctx());
        let all: usize = outline.entries.iter().map(|entry| entry.parts.len()).sum();
        let mut room = room - 2.0 * OUTLINE;
        if outline.entries.len() + all.min(outline.entries.len() * 8) > SEARCHED {
            let field = search_field(
                ui,
                egui::Id::new("rspice.publish.search"),
                "Search what goes on the page",
                "Search",
                width,
                &mut self.search,
            );
            room -= field.rect.height() + 5.0;
            ui.add_space(5.0);
            self.make_rows(outline);
        }
        let row_height = property_row_height(ui);
        let at_right = match self.at_right.take() {
            Some(made) if made.list == width => made,
            _ => at_right(ui, width, outline, &self.rows),
        };
        // All rows, or as many whole ones as there is room for. The height is
        // set here: a scroll area would take the height the window has now,
        // and the window takes its height from the list.
        let fits = (room / row_height).floor().max(LEAST_ROWS);
        let track = (self.whole as f32).min(fits) * row_height;
        let columns = [
            Column::reading("", 120.0).unsortable(),
            Column::words("", at_right.column)
                .align(Align::Right)
                .unsortable(),
        ];
        let rows = &self.rows;
        let open = &self.open;
        let searching = !self.search.trim().is_empty();
        let frame = egui::Frame::NONE
            .fill(t.color.bg_inset)
            .stroke(egui::Stroke::new(OUTLINE, t.color.border))
            .corner_radius(t.radius);
        let response = frame
            .show(ui, |ui| {
                let size = egui::vec2(width - 2.0 * OUTLINE, track);
                ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_min_size(size);
                    DataTable::new("rspice.publish.list", &columns, rows.len())
                        .tree()
                        .plain_rows()
                        .keys(&self.keys)
                        .state(&mut self.table)
                        .max_height(track)
                        .show(ui, |row| {
                            let name = name(outline, choices, rows[row], open, searching);
                            vec![name, about(&at_right.words[row])]
                        })
                })
                .inner
            })
            .inner;
        self.at_right = Some(at_right);
        if let Some((row, show)) = response.expand
            && let Row::Entry(entry) = self.rows[row]
        {
            let id = outline.entries[entry].id.clone();
            if show {
                self.open.insert(id);
            } else {
                self.open.remove(&id);
            }
            self.outline_changed();
            ui.ctx().request_repaint();
        }
        response
            .checked
            .is_some_and(|(row, on)| tick(outline, choices, self.rows[row], on))
    }
}

fn belongs_to_results(entry: &Entry) -> bool {
    matches!(entry.kind, EntryKind::Schematic | EntryKind::Result)
}

/// Whether the entry's parts are rows of their own. The one graph of a result
/// is the result.
fn has_parts(entry: &Entry) -> bool {
    entry.parts.len() > 1 && entry.can_be_ticked()
}

fn key(outline: &Outline, row: Row) -> RowKey {
    match row {
        Row::Entry(entry) => RowKey::from(outline.entries[entry].id.clone()),
        Row::Part(entry, part) => {
            let entry = &outline.entries[entry];
            RowKey::from(part_id(&entry.id, &entry.parts[part].id))
        }
        Row::Gone(index) => RowKey::from(format!("gone/{index}")),
    }
}

/// Fits the words at the right of `rows` into a list `width` wide. The names
/// of signals take the room that the names at the left leave.
fn at_right(ui: &Ui, width: f32, outline: &Outline, rows: &[Row]) -> AtRight {
    let wide =
        |text: &str| fitted_plain_width(ui, &[Cell::text(text)]) + TABLE_EDGE_INSET - CELL_PAD;
    let widest = |words: &[(String, Say)]| {
        let texts: BTreeSet<&str> = words.iter().map(|(text, _)| text.as_str()).collect();
        texts.into_iter().map(wide).fold(0.0, f32::max)
    };
    let mut words: Vec<(String, Say)> = rows.iter().map(|row| words(outline, *row)).collect();
    let most = width * 0.6;
    let least = widest(&words).min(most);
    let shown: Vec<_> = (rows.iter().enumerate())
        .filter_map(|(at, row)| Some((at, signals(outline, *row)?)))
        .collect();
    let named = shown.iter().map(|(at, _)| {
        let none = BTreeSet::new();
        name(outline, &Choices::default(), rows[*at], &none, false)
    });
    let named: Vec<Cell> = named.collect();
    let left = fitted_plain_width(ui, &named) + TABLE_EDGE_INSET + 2.0 * OUTLINE;
    let room = (width - left).clamp(least, most);
    for (at, (signals, rest)) in shown {
        words[at].0 = as_many(signals, rest, |text| wide(text) <= room);
    }
    AtRight {
        list: width,
        column: widest(&words).min(most),
        words,
    }
}

/// The signals that the one graph of a row shows, and what else is said
/// there. Nothing for a row with a warning.
fn signals(outline: &Outline, row: Row) -> Option<(&[String], &str)> {
    let (signals, about) = match row {
        Row::Part(entry, part) => (&outline.entries[entry].parts[part].signals, ""),
        Row::Entry(entry) => {
            let entry = &outline.entries[entry];
            let [only] = entry.parts.as_slice() else {
                return None;
            };
            if entry.state != EntryState::Ready || entry.is_new {
                return None;
            }
            (&only.signals, entry.about.as_str())
        }
        Row::Gone(_) => return None,
    };
    // The names stand for the "1 graph" that comes first.
    let rest = about.split_once(", ").map_or("", |(_, rest)| rest);
    (!signals.is_empty()).then_some((signals, rest))
}

/// As many of `names` as `fits` allows, one at least, and how many more there
/// are, with `rest` after them.
fn as_many(names: &[String], rest: &str, fits: impl Fn(&str) -> bool) -> String {
    let first = |count: usize| {
        let mut text = names[..count].join(", ");
        if count < names.len() {
            text.push_str(&format!(" and {} more", names.len() - count));
        }
        if !rest.is_empty() {
            text.push_str(&format!("; {rest}"));
        }
        text
    };
    let all = first(names.len());
    if fits(&all) {
        return all;
    }
    let mut text = first(1);
    for count in 2..names.len() {
        let longer = first(count);
        if !fits(&longer) {
            break;
        }
        text = longer;
    }
    text
}

/// The words at the right of a row, and how they stand out, but for the names
/// of its signals.
fn words(outline: &Outline, row: Row) -> (String, Say) {
    let last = || outline.version.unwrap_or_default();
    match row {
        Row::Part(..) => (String::new(), Say::Fact),
        Row::Gone(_) => (format!("On version {}, missing now", last()), Say::Caution),
        Row::Entry(entry) => {
            let entry = &outline.entries[entry];
            match &entry.state {
                EntryState::LeftOut(why) => (why.clone(), Say::Fact),
                EntryState::Warning(why) if entry.about.is_empty() || !entry.is_older => {
                    (why.clone(), Say::Caution)
                }
                EntryState::Warning(why) => {
                    let mut why = why.clone();
                    if let Some(first) = why.get_mut(..1) {
                        first.make_ascii_lowercase();
                    }
                    (format!("{}, {why}", entry.about), Say::Caution)
                }
                EntryState::Ready if entry.is_new => {
                    (format!("New since version {}", last()), Say::New)
                }
                EntryState::Ready => (entry.about.clone(), Say::Fact),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Say {
    Fact,
    New,
    Caution,
}

fn about((text, say): &(String, Say)) -> Cell {
    let cell = Cell::text(text.as_str());
    match say {
        Say::Fact => cell.secondary(),
        Say::New => cell.accented(),
        Say::Caution => cell.toned(Tone::Caution),
    }
}

fn name(
    outline: &Outline,
    choices: &Choices,
    row: Row,
    open: &BTreeSet<String>,
    searching: bool,
) -> Cell {
    match row {
        Row::Entry(index) => {
            let entry = &outline.entries[index];
            let can = entry.can_be_ticked();
            let cell =
                Cell::text(entry.name.as_str()).check(can && choices.ticked.contains(&entry.id));
            match (&entry.state, has_parts(entry)) {
                (EntryState::LeftOut(why), _) => cell.check_refused(Some(why.clone())).dimmed(),
                (_, true) => cell.twist(open.contains(&entry.id) || searching),
                (_, false) => cell,
            }
        }
        Row::Part(entry, part) => {
            let entry = &outline.entries[entry];
            let part = &entry.parts[part];
            let cell = Cell::text(part.name.as_str()).indent(1);
            match entry.kind {
                // A page shows the whole schematic or none of it.
                EntryKind::Schematic => cell.leaf(),
                _ => cell.check(choices.ticked.contains(&part_id(&entry.id, &part.id))),
            }
        }
        Row::Gone(index) => Cell::text(outline.gone[index].as_str())
            .check(false)
            .check_refused(Some("The project no longer has it".to_owned()))
            .dimmed(),
    }
}

/// Tick or clear what `row` names. An entry takes its parts with it, and a
/// result without a ticked graph is not ticked itself.
fn tick(outline: &Outline, choices: &mut Choices, row: Row, on: bool) -> bool {
    let set = |choices: &mut Choices, id: String, on: bool| {
        if on {
            choices.ticked.insert(id)
        } else {
            choices.ticked.remove(&id)
        }
    };
    match row {
        Row::Entry(index) => {
            let entry = &outline.entries[index];
            if !entry.can_be_ticked() {
                return false;
            }
            if entry.kind == EntryKind::Result {
                for part in &entry.parts {
                    set(choices, part_id(&entry.id, &part.id), on);
                }
            }
            set(choices, entry.id.clone(), on)
        }
        Row::Part(index, part) => {
            let entry = &outline.entries[index];
            let changed = set(choices, part_id(&entry.id, &entry.parts[part].id), on);
            let any = (entry.parts.iter())
                .any(|part| choices.ticked.contains(&part_id(&entry.id, &part.id)));
            set(choices, entry.id.clone(), any);
            changed
        }
        Row::Gone(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_publish::EntryPart;

    fn result(id: &str, parts: &[&str]) -> Entry {
        Entry {
            id: id.to_owned(),
            kind: EntryKind::Result,
            name: id.to_owned(),
            about: String::new(),
            state: EntryState::Ready,
            is_new: false,
            is_older: false,
            is_by_someone_else: false,
            parts: (parts.iter())
                .map(|part| EntryPart {
                    id: (*part).to_owned(),
                    name: (*part).to_owned(),
                    signals: Vec::new(),
                })
                .collect(),
        }
    }

    /// The names of the signals give way to the count of the rest, and what
    /// follows them is never cut.
    #[test]
    fn as_many_signals_are_named_as_fit() {
        let names: Vec<String> = ["V(out)", "V(in)", "I(R1)", "I(R2)", "gain"]
            .map(str::to_owned)
            .into();
        let within = |room: usize| as_many(&names, "2 values", |text| text.len() <= room);
        assert_eq!(within(99), "V(out), V(in), I(R1), I(R2), gain; 2 values");
        assert_eq!(within(41), "V(out), V(in), I(R1) and 2 more; 2 values");
        assert_eq!(within(40), "V(out), V(in) and 3 more; 2 values");
        assert_eq!(within(5), "V(out) and 4 more; 2 values");
        assert_eq!(as_many(&names[..1], "", |_| false), "V(out)");
    }

    /// A graph goes on the page only with its result, so the two ticks never
    /// disagree about whether the result is on it.
    #[test]
    fn a_result_is_ticked_while_one_of_its_graphs_is() {
        let outline = Outline {
            entries: vec![result("ac", &["gain", "phase"])],
            gone: Vec::new(),
            version: None,
            based_on: None,
        };
        let mut choices = Choices::default();
        let ticked = |choices: &Choices| choices.ticked.iter().cloned().collect::<Vec<_>>();

        tick(&outline, &mut choices, Row::Entry(0), true);
        assert_eq!(ticked(&choices), ["ac", "ac/gain", "ac/phase"]);
        tick(&outline, &mut choices, Row::Part(0, 0), false);
        assert_eq!(ticked(&choices), ["ac", "ac/phase"]);
        tick(&outline, &mut choices, Row::Part(0, 1), false);
        assert!(choices.ticked.is_empty());
        tick(&outline, &mut choices, Row::Part(0, 1), true);
        assert_eq!(ticked(&choices), ["ac", "ac/phase"]);
    }
}
