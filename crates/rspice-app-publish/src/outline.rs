//! Everything that could go on the page, in the order of the page's list.

use rspice_project::publication::{PageChoices, ProjectPublication, PublishedEntry};
use rspice_publication::format::BasedOn;

/// The list the author ticks.
#[derive(Debug, Clone, PartialEq)]
pub struct Outline {
    pub entries: Vec<Entry>,
    /// What the last version held and the project no longer has, by name.
    pub gone: Vec<String>,
    /// The version published last.
    pub version: Option<u32>,
    /// The page the project was downloaded from.
    pub based_on: Option<BasedOn>,
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The same after a restart, and for the next run of a result.
    pub id: String,
    pub kind: EntryKind,
    pub name: String,
    /// "3 graphs, 6 values", "29 lines, 4 comments".
    pub about: String,
    pub state: EntryState,
    /// The entry was not there when the last version was published.
    pub is_new: bool,
    /// The result is from before the schematic was changed.
    pub is_older: bool,
    /// Someone else wrote it, so the author has to say that it may be
    /// published.
    pub is_by_someone_else: bool,
    /// The sheets of the schematic, or the figures of a result.
    pub parts: Vec<EntryPart>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Schematic,
    Result,
    Notes,
    Netlist,
    /// A source, model or data file.
    File,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryState {
    Ready,
    /// It can go on the page, and the author should know this first.
    Warning(String),
    /// It cannot go on the page, and why.
    LeftOut(String),
}

/// A sheet or a figure. A figure is ticked by [`part_id`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryPart {
    pub id: String,
    pub name: String,
    /// The signals the figure shows, in the order of its legend. None for a
    /// sheet, and for a figure that shows something else.
    pub signals: Vec<String>,
}

impl Entry {
    #[must_use]
    pub fn can_be_ticked(&self) -> bool {
        !matches!(self.state, EntryState::LeftOut(_))
    }
}

/// How the figure `figure` of the result `result` is named in
/// [`PageChoices::ticked`].
#[must_use]
pub fn part_id(result: &str, figure: &str) -> String {
    format!("{result}/{figure}")
}

/// Whether `choices` puts the figure on the page.
pub(crate) fn shows(choices: &PageChoices, result: &str, figure: &str) -> bool {
    choices.ticked.contains(result) && choices.ticked.contains(&part_id(result, figure))
}

/// "1 graph", "3 graphs".
pub(crate) fn count(number: usize, what: &str) -> String {
    match number {
        1 => format!("1 {what}"),
        number => format!("{number} {what}s"),
    }
}

/// Marks what is new in `entries` since the last version, and lists what is
/// gone from it.
pub(crate) fn since_last_version(
    published: &ProjectPublication,
    mut entries: Vec<Entry>,
) -> Outline {
    let last = published.version.as_ref();
    let mut gone = Vec::new();
    if let Some(last) = last {
        for entry in &mut entries {
            entry.is_new = !last.entries.contains_key(&entry.id);
        }
        gone.extend(
            (last.entries.iter())
                .filter(|(id, held)| held.on_page && !entries.iter().any(|entry| entry.id == **id))
                .map(|(_, held)| held.name.clone()),
        );
    }
    Outline {
        entries,
        gone,
        version: last.map(|last| last.number),
        based_on: published.based_on.clone(),
    }
}

impl Outline {
    /// What the next version compares itself with, once this one is
    /// published with `choices`.
    #[must_use]
    pub fn as_published(
        &self,
        choices: &PageChoices,
    ) -> std::collections::BTreeMap<String, PublishedEntry> {
        self.entries
            .iter()
            .map(|entry| {
                let held = PublishedEntry {
                    name: entry.name.clone(),
                    on_page: entry.can_be_ticked() && choices.ticked.contains(&entry.id),
                };
                (entry.id.clone(), held)
            })
            .collect()
    }
}
