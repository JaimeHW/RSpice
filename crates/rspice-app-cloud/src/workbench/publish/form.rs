//! What the author fills in for a page.

use std::collections::{BTreeMap, BTreeSet};

use rspice_app_publish::{
    Contents, Entry, EntryKind, OpensWith, Outline, ResultNote, megabytes, part_id,
};
use rspice_cloud_client::contract::MAX_WHAT_CHANGED;
use rspice_project::publication::PageChoices;
use rspice_publication::check::{MAX_AUTHOR, MAX_SUMMARY, MAX_TITLE};
use uuid::Uuid;

use super::list::{List, Selected};
use crate::services::cloud_account::CloudSessionSnapshot;

pub(super) struct Form {
    pub choices: PageChoices,
    pub outline: Outline,
    pub list: List,
    pub what_changed: String,
    /// Whether search engines may list the page: 0 or 1, as the choice shows
    /// them.
    pub listed: usize,
    /// Whether the author chose that, rather than the page being so.
    chose_listed: bool,
    /// Whether the author wants a page of its own for this, although the
    /// project has one.
    pub is_new_page: bool,
    /// Whether the author's name still comes from the account.
    names_author: bool,
    /// The author says that the ticked models of others may be published.
    pub confirmed: bool,
    /// The newest version that the author knows of.
    pub seen: u32,
    /// The address of the page, should it be a new one.
    pub new_slug: String,
    /// How much each entry adds to a page that is too large, by its id.
    pub sizes: BTreeMap<String, u64>,
    /// What was typed to find what the page opens with.
    pub opens_search: String,
    /// How tall the form is below its list.
    pub below_list: f32,
}

/// What the note in the form belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NoteOn {
    /// The page.
    Page,
    /// A result, shown beside one of its figures.
    Result {
        result: String,
        figure: String,
        /// What the author knows the figure by.
        name: String,
    },
}

impl Form {
    /// The form for `contents`, with what was filled in `before`. `None` when
    /// there is nothing to publish.
    pub(super) fn new(
        contents: &Contents,
        before: Option<Self>,
        account: &CloudSessionSnapshot,
    ) -> Option<Self> {
        let (choices, what_changed, listed, chose_listed, is_new_page) = match before {
            Some(before) => (
                before.choices_now(contents),
                before.what_changed,
                before.listed,
                before.chose_listed,
                before.is_new_page,
            ),
            None => (contents.choices(), String::new(), 0, false, false),
        };
        let outline = contents.outline(&choices);
        let has_something = (outline.entries.iter())
            .any(|entry| !matches!(entry.kind, EntryKind::Notes | EntryKind::Project));
        if !has_something {
            return None;
        }
        let mut form = Self {
            names_author: choices.author.is_empty(),
            seen: outline.version.unwrap_or(0),
            choices,
            outline,
            list: List::default(),
            what_changed,
            listed,
            chose_listed,
            is_new_page,
            confirmed: false,
            new_slug: rspice_cloud_client::contract::new_publication_slug(Uuid::new_v4()),
            sizes: BTreeMap::new(),
            opens_search: String::new(),
            below_list: 0.0,
        };
        form.compare();
        form.select_first();
        form.name_author(account);
        Some(form)
    }

    /// The choices, with what the project has got since the form was filled
    /// in. A page that is new starts with everything, so that is ticked too.
    fn choices_now(&self, contents: &Contents) -> PageChoices {
        let mut choices = self.choices.clone();
        if !self.is_new_page && contents.outline(&choices).version.is_some() {
            return choices;
        }
        let known: BTreeSet<String> = (self.outline.entries.iter())
            .filter(|entry| entry.can_be_ticked())
            .flat_map(|entry| {
                let parts = entry.parts.iter();
                parts
                    .map(|part| part_id(&entry.id, &part.id))
                    .chain([entry.id.clone()])
            })
            .collect();
        let new = contents.first_choices().ticked;
        choices.ticked.extend(new.difference(&known).cloned());
        choices
    }

    /// Select what the page opens with, so its note is at hand.
    fn select_first(&mut self) {
        let selected = match &self.choices.opens {
            Some(OpensWith::Figure { result, figure }) => Some((result.clone(), figure.clone())),
            _ => (self.outline.entries.iter())
                .find(|entry| {
                    entry.kind == EntryKind::Result && self.choices.ticked.contains(&entry.id)
                })
                .and_then(|entry| Some((entry.id.clone(), entry.parts.first()?.id.clone()))),
        };
        let Some((result, figure)) = selected else {
            return;
        };
        let has_parts =
            (self.outline.entries.iter()).any(|entry| entry.id == result && entry.parts.len() > 1);
        let part = has_parts.then_some(figure.as_str());
        self.list.select(&self.outline, &result, part);
    }

    /// Name the author as the account does, until somebody writes a name.
    pub(super) fn name_author(&mut self, account: &CloudSessionSnapshot) {
        let principal = account.principal.as_ref();
        if self.names_author
            && self.choices.author.is_empty()
            && let Some(name) = principal.and_then(|principal| principal.display_name.clone())
        {
            self.choices.author = name;
            self.names_author = false;
        }
    }

    /// The page as the server has it is `listed`.
    pub(super) fn server_says(&mut self, listed: bool) {
        if !self.chose_listed {
            self.listed = usize::from(listed);
        }
    }

    pub(super) fn chose_listed(&mut self) {
        self.chose_listed = true;
    }

    /// The choices changed: say what the list says of them now.
    pub(super) fn refresh(&mut self, contents: &Contents) {
        self.outline = contents.outline(&self.choices);
        self.compare();
        self.say_sizes();
        self.list.outline_changed();
    }

    /// Say what the entries add that make a page large.
    fn say_sizes(&mut self) {
        for entry in &mut self.outline.entries {
            if let Some(bytes) = self
                .sizes
                .get(&entry.id)
                .filter(|bytes| **bytes > 1_000_000)
            {
                entry.about = format!("{}, {}", entry.about, megabytes(*bytes));
            }
        }
    }

    /// Leave out how the list differs from the last version when the page is
    /// not a version of that one.
    fn compare(&mut self) {
        if self.is_new_page {
            self.outline.version = None;
            self.outline.gone.clear();
            for entry in &mut self.outline.entries {
                entry.is_new = false;
            }
        }
    }

    /// The choices without what the page cannot show any more.
    pub(super) fn for_page(&self) -> PageChoices {
        let mut choices = self.choices.clone();
        let is_there = match &choices.opens {
            None => true,
            Some(opens) => self.opening_views().iter().any(|view| view.opens == *opens),
        };
        if !is_there {
            choices.opens = None;
        }
        choices
    }

    /// The ticked models that someone else wrote, by name.
    pub(super) fn models_of_others(&self) -> Vec<String> {
        (self.outline.entries.iter())
            .filter(|entry| entry.is_by_someone_else && self.is_ticked(entry))
            .map(|entry| entry.name.clone())
            .collect()
    }

    pub(super) fn is_ticked(&self, entry: &Entry) -> bool {
        entry.can_be_ticked() && self.choices.ticked.contains(&entry.id)
    }

    /// Why the form cannot be published, in a few words.
    pub(super) fn missing(&self) -> Option<&'static str> {
        if self.choices.title.trim().is_empty() {
            Some("The title is missing")
        } else if self.choices.author.trim().is_empty() {
            Some("The author is missing")
        } else if !(self.outline.entries.iter()).any(|entry| self.is_ticked(entry)) {
            Some("Nothing is ticked")
        } else if !self.confirmed && !self.models_of_others().is_empty() {
            Some("Confirm the model text, or leave it out")
        } else {
            None
        }
    }

    /// How many graphs and tables on the page are from before the schematic
    /// was changed.
    pub(super) fn older_graphs(&self) -> usize {
        (self.outline.entries.iter())
            .filter(|entry| entry.is_older && self.is_ticked(entry))
            .map(|entry| {
                (entry.parts.iter())
                    .filter(|part| {
                        let id = part_id(&entry.id, &part.id);
                        self.choices.ticked.contains(&id)
                    })
                    .count()
            })
            .sum()
    }

    /// Everything on the page that it can open with.
    pub(super) fn opening_views(&self) -> Vec<OpeningView> {
        let mut views = Vec::new();
        for entry in &self.outline.entries {
            if !self.is_ticked(entry) {
                continue;
            }
            for part in &entry.parts {
                let opens = match entry.kind {
                    EntryKind::Schematic => OpensWith::Sheet(part.id.clone()),
                    EntryKind::Result => {
                        if !(self.choices.ticked).contains(&part_id(&entry.id, &part.id)) {
                            continue;
                        }
                        OpensWith::Figure {
                            result: entry.id.clone(),
                            figure: part.id.clone(),
                        }
                    }
                    _ => continue,
                };
                // The list names a schematic of one sheet, and not its sheet.
                let name = match entry.kind {
                    EntryKind::Schematic if entry.parts.len() == 1 => &entry.name,
                    _ => &part.name,
                };
                views.push(OpeningView {
                    group: entry.name.clone(),
                    name: name.clone(),
                    opens,
                });
            }
        }
        views
    }

    /// What the note field is about: the selected result, or the page.
    pub(super) fn note_on(&self) -> NoteOn {
        let Some(Selected { entry, part }) = self.list.selected() else {
            return NoteOn::Page;
        };
        let Some(entry) = self.outline.entries.get(entry) else {
            return NoteOn::Page;
        };
        if entry.kind != EntryKind::Result || !self.is_ticked(entry) {
            return NoteOn::Page;
        }
        // A result has one note. It stays beside the figure it was written
        // for.
        let written = (self.choices.result_notes.get(&entry.id))
            .and_then(|note| entry.parts.iter().find(|part| part.id == note.figure));
        let selected = part.and_then(|part| entry.parts.get(part));
        match written.or(selected).or_else(|| entry.parts.first()) {
            Some(part) => NoteOn::Result {
                result: entry.id.clone(),
                figure: part.id.clone(),
                name: part.name.clone(),
            },
            None => NoteOn::Page,
        }
    }

    pub(super) fn note(&self, on: &NoteOn) -> &str {
        match on {
            NoteOn::Page => &self.choices.note,
            NoteOn::Result { result, .. } => {
                (self.choices.result_notes.get(result)).map_or("", |note| note.text.as_str())
            }
        }
    }

    pub(super) fn set_note(&mut self, on: NoteOn, text: String) {
        match on {
            NoteOn::Page => self.choices.note = text,
            NoteOn::Result { result, .. } if text.is_empty() => {
                self.choices.result_notes.remove(&result);
            }
            NoteOn::Result { result, figure, .. } => {
                let note = ResultNote { text, figure };
                self.choices.result_notes.insert(result, note);
            }
        }
    }

    /// Keep each text as long as a page takes it.
    pub(super) fn shorten(&mut self) {
        for (text, most) in [
            (&mut self.choices.title, MAX_TITLE),
            (&mut self.choices.author, MAX_AUTHOR),
            (&mut self.choices.summary, MAX_SUMMARY),
            (&mut self.what_changed, MAX_WHAT_CHANGED),
        ] {
            keep_within(text, most);
        }
    }
}

/// Cut `text` after `most` characters.
pub(super) fn keep_within(text: &mut String, most: usize) {
    if let Some((end, _)) = text.char_indices().nth(most) {
        text.truncate(end);
    }
}

/// A sheet or a figure that the page can open with.
pub(super) struct OpeningView {
    /// The schematic, or the result.
    pub group: String,
    pub name: String,
    pub opens: OpensWith,
}
