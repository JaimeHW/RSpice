//! One status for each of the project's model files, in the words every
//! place that lists one says it in: Simulate's Models card, Project >
//! Dependencies and the Models page.
//!
//! A file is in the project, or linked by its path; a linked file is found
//! where the project says it is, or not, and holds what it held when it was
//! read, or has changed on disk since. A file may also define a name another
//! source the open test reads defines too: both load, the first in the
//! lookup order is used, and the status says so in both places.
//!
//! What a linked file holds on disk is read on events, never on a frame;
//! which names another source also defines is read again only when the
//! catalogue or the open test moves, so a frame in which neither moved
//! reads nothing.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use rspice_model_library::lookup::{DefinitionKind, ModelSource};

use crate::state::model_library::{ModelLibrary, ModelSourceAuthority};
use crate::state::notices::{NoticeKind, NoticeOffer};

use super::Model;
use super::model_files_on_disk::{ModelFilesLook, OnDisk};

/// Where one model file stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelFileState {
    /// A linked file, read where the project says it is, as it was read.
    Found,
    /// A file kept in the project: copied into it, or models written in
    /// Models.
    InProject,
    /// The linked file, or a file it includes, cannot be read: `file` names
    /// the first, and `more` counts the others.
    NotFound { file: String, more: usize },
    /// The linked file, or a file it includes, changed on disk since it was
    /// read: `file` names the first, and `more` counts the others. A run
    /// reads it as it is now.
    Changed { file: String, more: usize },
    /// A file kept in the project lacks `missing` of the `files` it reads.
    Incomplete { missing: usize, files: usize },
    /// No model file was ever read for the library.
    NoModelFiles,
}

/// How much a status asks of the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModelFileMark {
    /// Nothing: the file reads.
    None,
    /// A run reads the file, as it is now.
    Caution,
    /// A run cannot read the file.
    Error,
}

/// One name a model file defines that another source the open test reads
/// defines too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedName {
    /// The name, as the file spells it.
    pub name: String,
    /// Whether a run takes the name from this file: no source before it
    /// defines it.
    pub used: bool,
    /// Every other source that defines it, in lookup order, by the name it
    /// is listed under.
    pub others: Vec<String>,
}

/// Where one of the project's model files stands, and the names it shares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFileStatus {
    pub state: ModelFileState,
    /// How many files the library reads: the file and its includes.
    pub files: usize,
    /// The names it defines that another source the open test reads also
    /// defines, by name.
    pub shared: Vec<SharedName>,
}

impl ModelFileStatus {
    /// The status in one word or two, as every place says it.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self.state {
            ModelFileState::Found => "Found",
            ModelFileState::InProject => "In project",
            ModelFileState::NotFound { .. } => "Not found",
            ModelFileState::Changed { .. } => "Changed",
            ModelFileState::Incomplete { .. } => "Incomplete",
            ModelFileState::NoModelFiles => "No model files",
        }
    }

    /// How much the status asks of the reader.
    #[must_use]
    pub const fn mark(&self) -> ModelFileMark {
        match self.state {
            ModelFileState::Found | ModelFileState::InProject => ModelFileMark::None,
            ModelFileState::Changed { .. } => ModelFileMark::Caution,
            ModelFileState::NotFound { .. }
            | ModelFileState::Incomplete { .. }
            | ModelFileState::NoModelFiles => ModelFileMark::Error,
        }
    }

    /// Whether a run can read the file: it is not marked as an error.
    #[must_use]
    pub fn readable(&self) -> bool {
        self.mark() != ModelFileMark::Error
    }

    /// What more there is to say: which file a problem is about, or how
    /// many files a sound one reads.
    #[must_use]
    pub fn detail(&self) -> String {
        let more = |count: usize| match count {
            0 => String::new(),
            count => format!(" \u{00b7} and {count} more"),
        };
        match &self.state {
            ModelFileState::Found | ModelFileState::InProject => model_files(self.files),
            ModelFileState::NotFound { file, more: others } => {
                format!("{file} cannot be read{}", more(*others))
            }
            ModelFileState::Changed { file, more: others } => {
                format!("{file} changed on disk since it was read{}", more(*others))
            }
            ModelFileState::Incomplete { missing, files } => {
                format!(
                    "{missing} of {} not kept in the project",
                    model_files(*files)
                )
            }
            ModelFileState::NoModelFiles => {
                "No model file has been read for this library".to_owned()
            }
        }
    }

    /// The names the file shares, in a few words for a cell: one name and
    /// where else it is defined, or how many names.
    #[must_use]
    pub fn shared_label(&self) -> Option<String> {
        match self.shared.as_slice() {
            [] => None,
            [one] => Some(format!("{} also in {}", one.name, one.others.join(", "))),
            many => Some(format!("{} names also elsewhere", many.len())),
        }
    }

    /// The names the file shares, each with where else it is defined and
    /// which definition a run uses, one sentence each.
    #[must_use]
    pub fn shared_words(&self) -> Option<String> {
        if self.shared.is_empty() {
            return None;
        }
        Some(
            self.shared
                .iter()
                .map(|shared| {
                    let others = shared.others.join(", ");
                    if shared.used {
                        format!(
                            "{} is also defined in {others}; a run uses this file's.",
                            shared.name
                        )
                    } else {
                        let first = shared.others.first().map_or("", String::as_str);
                        format!(
                            "{} is also defined in {others}; a run uses the one in {first}.",
                            shared.name
                        )
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
}

fn model_files(count: usize) -> String {
    format!("{count} model file{}", if count == 1 { "" } else { "s" })
}

/// The names each library shares, as last read, and the stamps of the
/// catalogue and the test they were read from. Runtime only: a copy of the
/// model reads its own.
#[derive(Debug, Default)]
pub(super) struct SharedNamesMemo(RefCell<Option<SharedNames>>);

type SharedNames = ([u64; 2], Arc<BTreeMap<String, Vec<SharedName>>>);

impl Clone for SharedNamesMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// The project's model files a run cannot read because a file they read
    /// is not where the project expects it, by the library each was read
    /// into, in the order a run looks names up. As of the last look at the
    /// files on disk.
    #[must_use]
    pub fn missing_model_files(&self) -> Vec<String> {
        self.model_library_manager
            .lookup_order()
            .into_iter()
            .filter(|library| {
                matches!(
                    self.model_file_state(library),
                    ModelFileState::NotFound { .. }
                )
            })
            .map(|library| library.name.clone())
            .collect()
    }

    /// Look at the model files of the project just opened, and once that is
    /// done say those that are not where the project expects them. A browser
    /// says what it cannot read of a project its own way when the project
    /// opens.
    pub fn report_missing_model_files(&mut self) {
        if !cfg!(target_arch = "wasm32") {
            self.start_look(ModelFilesLook::WhatMoved, true);
        }
    }

    /// Say once that the project's model files are not where the project
    /// expects them, when any is not: one notice for all of them, never one
    /// for each, offering Locate… for the first when it can be located. The
    /// Console line names every file not found.
    pub(super) fn say_missing_model_files(&mut self) {
        let missing = self.missing_model_files();
        let Some(first) = missing.first() else {
            return;
        };
        let files = missing
            .iter()
            .filter_map(|library| match self.model_file_status(library)?.state {
                ModelFileState::NotFound { file, .. } => Some(file),
                _ => None,
            })
            .collect::<Vec<_>>();
        let paths = missing
            .iter()
            .flat_map(|library| self.model_files_on_disk_findings(library))
            .filter(|finding| finding.on_disk == OnDisk::Unreadable)
            .map(|finding| finding.path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let refusal = self.model_file_locate_refusal(first);
        let (title, detail) = missing_files_words(&files, refusal.as_deref());
        let offer = if refusal.is_none() {
            NoticeOffer::LocateModelFile
        } else {
            NoticeOffer::ShowInConsole
        };
        self.report(
            NoticeKind::Error,
            title.to_owned(),
            detail,
            Some(&paths),
            offer,
            None,
        );
    }

    /// Where the project's model file `library` stands, by the library it
    /// was read into; none when the project holds no such library.
    #[must_use]
    pub fn model_file_status(&self, library: &str) -> Option<ModelFileStatus> {
        let library = self.model_library_manager.get_library(library)?;
        Some(ModelFileStatus {
            state: self.model_file_state(library),
            files: library.source_closure.len(),
            shared: self
                .shared_names()
                .get(&library.name)
                .cloned()
                .unwrap_or_default(),
        })
    }

    /// Why the project's model file `library` cannot be located now, if it
    /// cannot: in a browser, in a project open read-only, gone from the
    /// project, or written in Models, which is no file on disk. Every door
    /// to Locate gives these words.
    #[must_use]
    pub fn model_file_locate_refusal(&self, library: &str) -> Option<String> {
        if cfg!(target_arch = "wasm32") {
            return Some("A browser cannot read a model file of this computer.".to_owned());
        }
        if self.safe_mode.project_read_only() {
            return Some("The project is open read-only.".to_owned());
        }
        let Some(held) = self.model_library_manager.get_library(library) else {
            return Some(format!("{library} is no longer in the project."));
        };
        match held.source_authority {
            ModelSourceAuthority::ProjectOwned { .. } => Some(format!(
                "{library} is written in Models, not a file on disk."
            )),
            _ if held.root_path.is_none() => Some(format!("{library} was not read from a file.")),
            _ => None,
        }
    }

    fn model_file_state(&self, library: &ModelLibrary) -> ModelFileState {
        let authority = library.source_authority;
        let files = library.source_closure.len();
        if library.root_path.is_none() || files == 0 {
            return ModelFileState::NoModelFiles;
        }
        if authority.uses_retained_bytes() {
            let kept: BTreeSet<_> = library
                .source_contents
                .iter()
                .map(|content| &content.path)
                .collect();
            let missing = library
                .source_closure
                .iter()
                .filter(|pin| !kept.contains(&pin.path))
                .count();
            if missing > 0 {
                return ModelFileState::Incomplete { missing, files };
            }
        }
        let findings = self.model_files_on_disk_findings(&library.name);
        let (unread, changed): (Vec<_>, Vec<_>) = findings
            .iter()
            .partition(|finding| finding.on_disk == OnDisk::Unreadable);
        if let Some(first) = unread.first() {
            return ModelFileState::NotFound {
                file: file_name(&first.path),
                more: unread.len() - 1,
            };
        }
        if let Some(first) = changed.first() {
            return ModelFileState::Changed {
                file: file_name(&first.path),
                more: changed.len() - 1,
            };
        }
        if matches!(authority, ModelSourceAuthority::External) {
            ModelFileState::Found
        } else {
            ModelFileState::InProject
        }
    }

    /// The names each library defines that another source the open test
    /// reads defines too, read again only when the catalogue or the test
    /// moves.
    fn shared_names(&self) -> Arc<BTreeMap<String, Vec<SharedName>>> {
        let key = [
            self.model_library_manager.content_stamp(),
            self.sim_setup.setup.content_stamp(),
        ];
        if let Some((read, shared)) = &*self.shared_names_memo.0.borrow()
            && *read == key
        {
            return Arc::clone(shared);
        }
        let shared = Arc::new(self.read_shared_names());
        *self.shared_names_memo.0.borrow_mut() = Some((key, Arc::clone(&shared)));
        shared
    }

    fn read_shared_names(&self) -> BTreeMap<String, Vec<SharedName>> {
        let manager = &self.model_library_manager;
        let lookup =
            manager.model_lookup(&self.sim_setup.model_file_choices, &self.sections_named());
        let mut shared = BTreeMap::<String, Vec<SharedName>>::new();
        for twice in lookup.defined_twice() {
            let listed = twice
                .sources
                .iter()
                .map(|source| self.source_listed_as(source))
                .collect::<Vec<_>>();
            for (at, source) in twice.sources.iter().enumerate() {
                let (ModelSource::File(name) | ModelSource::ProjectModels(name)) = source else {
                    continue;
                };
                let Some(library) = manager.get_library(name) else {
                    continue;
                };
                let names = shared.entry(library.name.clone()).or_default();
                let spelled = spelling(library, twice.kind, &twice.name);
                // A family of size bins and one of its bins are one name to
                // the reader.
                if names
                    .iter()
                    .any(|known| known.name.eq_ignore_ascii_case(&spelled))
                {
                    continue;
                }
                names.push(SharedName {
                    name: spelled,
                    used: at == 0,
                    others: listed
                        .iter()
                        .enumerate()
                        .filter(|(other, _)| *other != at)
                        .map(|(_, listed)| listed.clone())
                        .collect(),
                });
            }
        }
        shared
    }

    /// The name a source is listed under: a file by its file name, the
    /// project's own models and the RSpice library by theirs.
    fn source_listed_as(&self, source: &ModelSource) -> String {
        match source {
            ModelSource::File(name) => self
                .model_library_manager
                .get_library(name)
                .and_then(|library| library.root_path.as_deref())
                .and_then(Path::file_name)
                .map_or_else(|| name.clone(), |file| file.to_string_lossy().into_owned()),
            ModelSource::ProjectModels(name) => name.clone(),
            ModelSource::RSpiceLibrary => source.name().to_owned(),
        }
    }
}

/// `name`, which the lookup holds in lower case, as `library` spells it.
fn spelling(library: &ModelLibrary, kind: DefinitionKind, name: &str) -> String {
    let found = match kind {
        DefinitionKind::Model => library
            .models
            .keys()
            .chain(library.top_level_models.keys())
            .chain(
                library
                    .section_models
                    .values()
                    .flat_map(|models| models.keys()),
            )
            .find(|held| held.eq_ignore_ascii_case(name))
            .cloned(),
        DefinitionKind::Subcircuit => library
            .subcircuits
            .values()
            .map(|subcircuit| &subcircuit.name)
            .find(|held| held.eq_ignore_ascii_case(name))
            .cloned(),
    };
    found.unwrap_or_else(|| name.to_owned())
}

/// The notice for model files not found, `files` naming one for each in
/// the order a run reads them: its title, and what happened and what to do,
/// or, under `refusal`, why the first cannot be located now.
fn missing_files_words(files: &[String], refusal: Option<&str>) -> (&'static str, String) {
    let (title, they, them, are) = match files {
        [_] => ("Model file not found", "It", "it", "is"),
        _ => ("Model files not found", "They", "them", "are"),
    };
    let named = match files {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        [first, second, third, rest @ ..] => {
            format!("{first}, {second}, {third} and {} more", rest.len())
        }
    };
    let happened = format!(
        "{named} {are} not where the project expects {them}, so a run that reads {them} \
         cannot start."
    );
    let next = match (refusal, files) {
        (Some(refusal), _) => format!("{refusal} {they} cannot be located now."),
        (None, [_]) => {
            "Use Locate\u{2026} to point the project at the file where it is now.".to_owned()
        }
        (None, [_, ..]) => {
            "Use Locate\u{2026} to point the project at them where they are now.".to_owned()
        }
        (None, []) => String::new(),
    };
    (title, format!("{happened} {next}"))
}

/// The last part of `path`, or all of it when it has none.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}
