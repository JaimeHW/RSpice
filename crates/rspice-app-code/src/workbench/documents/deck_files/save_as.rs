//! One reviewed plan for where a deck and its includes will be saved.
//! All files are staged beside their targets. Publish the root last.

use super::*;
use sha2::Digest as _;
use std::collections::BTreeMap;
use std::io::{self, Write as _};

use super::jobs::{Cancel, Job, JobError};
use rspice_simulation::netlist_preparation::IncludeSearchChain;
use std::collections::HashMap;

#[derive(Debug)]
pub enum Request {
    Inspect,
    Target(PathBuf),
    Form(SaveAsForm),
    Approved(Box<Review>),
}

#[derive(Debug)]
pub enum Outcome {
    Cancelled,
    Picker,
    Form(SaveAsForm),
    Review(Box<Review>),
    Published(Published),
}

#[derive(Debug)]
pub struct Published {
    next: Box<DeckFiles>,
    remap: Vec<(String, String)>,
    /// The files whose text the save changed, each include by its new key:
    /// a link in them leads to another place.
    rewritten: Vec<Option<String>>,
    stored: bool,
}

#[derive(Debug, Clone)]
pub struct Pending {
    original: DeckFiles,
    search: Search,
    job: Job<Outcome>,
    messages: MessageCatalog,
}

impl Pending {
    pub fn start(
        model: &Model,
        netlist: &NetlistDocumentState,
        request: Request,
        messages: MessageCatalog,
    ) -> Result<Self, String> {
        let deck = netlist
            .front_deck()
            .and_then(|deck| files_read(netlist, deck.id))
            .ok_or_else(|| messages.text(MessageId::NetlistNoDeckOpen))?;
        // The files that show with the deck: an edit in one of them that
        // the deck no longer includes holds Save As. Another deck's files
        // are left to that deck.
        let own: Vec<PathBuf> = std::iter::once(deck.root.path.clone())
            .chain(
                netlist
                    .decks
                    .includes_of(deck.id)
                    .map(|file| file.path.clone()),
            )
            .collect();
        if std::iter::once(&deck.root)
            .chain(&deck.includes)
            .any(|f| f.pending_save.is_some())
        {
            return Err(messages.text(MessageId::NetlistSaveAsWaitForSave));
        }
        let original = deck.clone();
        let search = Search::capture(model);
        let manager = deck
            .is_stored()
            .then(|| model.model_library_manager.clone());
        let settings = search.clone();
        let job = Job::start(move |cancel| {
            let search = settings.chain();
            let (target, choice) = match request {
                Request::Inspect => {
                    return if dependencies_with(&search, &deck)?.is_empty() {
                        Ok(Outcome::Picker)
                    } else {
                        Ok(Outcome::Form(SaveAsForm::at(&deck, &deck.root.path)))
                    };
                }
                Request::Approved(review) => {
                    if !deck.same_revision(&review.original) {
                        return Err(messages.text(MessageId::NetlistSaveAsDeckChanged).into());
                    }
                    return review
                        .publish(&search, messages, &cancel)
                        .map(Outcome::Published);
                }
                Request::Target(path) => (path, None),
                Request::Form(form) => {
                    if deck.root.path != form.source {
                        return Err(messages.text(MessageId::NetlistSaveAsOtherDeck).into());
                    }
                    (
                        form.target(messages)?,
                        Some(if form.copy {
                            Links::Copy
                        } else {
                            Links::Original
                        }),
                    )
                }
            };
            let target = std::path::absolute(&target).map_err(|error| {
                messages.format(
                    MessageId::NetlistSaveAsTargetUnchecked,
                    &[("name", &file_name(&target)), ("error", &error.to_string())],
                )
            })?;
            if let Some(manager) = manager {
                let next = save_stored_deck_as_files(&manager, &deck, &target, messages, &cancel)?;
                return Ok(Outcome::Published(Published {
                    next: Box::new(next.into()),
                    remap: Vec::new(),
                    rewritten: Vec::new(),
                    stored: true,
                }));
            }
            if file_identity(&deck.root.path) == file_identity(&target) {
                let mut next = deck;
                save_file_with(&mut next.root, messages, &cancel)?;
                return Ok(Outcome::Published(Published {
                    next: Box::new(next),
                    remap: Vec::new(),
                    rewritten: Vec::new(),
                    stored: false,
                }));
            }
            let mut review = Review::plan(&search, &deck, &own, &target, messages)?;
            if let Some(links) = choice {
                review.choice = Some(links);
            } else if review.choice.is_none() {
                return Ok(Outcome::Form(SaveAsForm::at(&deck, &target)));
            }
            if review.will_replace() {
                Ok(Outcome::Review(Box::new(review)))
            } else {
                review
                    .publish(&search, messages, &cancel)
                    .map(Outcome::Published)
            }
        })
        .map_err(|error| error.text(messages))?;
        Ok(Self {
            original,
            search,
            job,
            messages,
        })
    }

    pub fn cancel(&self) {
        self.job.cancel();
    }

    pub fn poll(
        &self,
        model: &Model,
        netlist: &NetlistDocumentState,
    ) -> Option<Result<Outcome, String>> {
        let outcome = self.job.poll()?;
        if cancelled(&outcome, self.job.cancelled()) {
            return Some(Ok(Outcome::Cancelled));
        }
        let outcome = outcome.map_err(|error| error.text(self.messages));
        if !files_read(netlist, self.original.id)
            .is_some_and(|now| now.same_revision(&self.original))
            || !self.search.current(model)
        {
            return Some(Err(match outcome {
                Ok(Outcome::Published(saved)) => self.messages.format(
                    MessageId::NetlistSaveAsEditedMeanwhile,
                    &[("name", &saved.next.root.name())],
                ),
                Err(error) => error,
                _ => self.messages.text(MessageId::NetlistSaveAsDeckChanged),
            }));
        }
        Some(outcome)
    }
}

/// The deck `id` with every include file open that it reads, whichever
/// deck it shows with, as a run reads them: those that show with it, and
/// each file on disk another deck holds. Save As copies a file from its
/// tab, unsaved edits and all, rather than from the disk. Their texts are
/// shared, not copied.
fn files_read(netlist: &NetlistDocumentState, id: DeckId) -> Option<DeckFiles> {
    use crate::workbench::documents::open_decks::FileKey;

    Some(DeckFiles {
        deck: netlist.decks.get(id)?.clone(),
        includes: netlist
            .decks
            .shared()
            .filter(|held| held.deck == id || matches!(held.key, FileKey::Disk(_)))
            .map(|held| held.file.clone())
            .collect(),
    })
}

/// Whether a Save As job that ended with `outcome` was cancelled: it
/// stopped because it was, or it was cancelled (`cancel_asked`) before the
/// question it came back with could be asked. A file it published stays
/// published, and a failure whose rollback has something to say is told.
fn cancelled(outcome: &Result<Outcome, JobError>, cancel_asked: bool) -> bool {
    match outcome {
        Err(JobError::Cancelled) => true,
        Ok(Outcome::Picker | Outcome::Form(_) | Outcome::Review(_)) => cancel_asked,
        Ok(Outcome::Cancelled | Outcome::Published(_))
        | Err(JobError::Busy | JobError::Stopped | JobError::Failed(_)) => false,
    }
}

/// Resolve existing ancestors too. Otherwise a reparse point or symlink
/// switched between review and publication could redirect a brand-new file.
fn destination_identity(target: &Path, messages: MessageCatalog) -> Result<PathBuf, String> {
    if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(messages.format(
            MessageId::NetlistSaveAsSymbolicLink,
            &[("name", &file_name(target))],
        ));
    }
    let mut parent = target;
    let mut suffix = Vec::new();
    loop {
        match parent.canonicalize() {
            Ok(mut path) => {
                for name in suffix.into_iter().rev() {
                    path.push(name);
                }
                return Ok(path);
            }
            Err(error)
                if error.kind() == io::ErrorKind::NotFound && parent.file_name().is_some() =>
            {
                if std::fs::symlink_metadata(parent).is_ok() {
                    return Err(messages.format(
                        MessageId::NetlistSaveAsBrokenLink,
                        &[("path", &path_text(parent))],
                    ));
                }
                suffix.push(parent.file_name().unwrap());
                parent = parent
                    .parent()
                    .ok_or_else(|| messages.text(MessageId::NetlistSaveAsChooseFolder))?;
            }
            Err(error) => {
                return Err(messages.format(
                    MessageId::NetlistSaveAsTargetUnchecked,
                    &[("name", &file_name(target)), ("error", &error.to_string())],
                ));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Links {
    Copy,
    Original,
}

/// The file and folder stay editable until Save is pressed. No files are
/// created by opening, browsing, or cancelling this form.
#[derive(Debug, Clone)]
pub struct SaveAsForm {
    pub source: PathBuf,
    pub folder: String,
    pub name: String,
    pub copy: bool,
    pub error: Option<String>,
}

impl SaveAsForm {
    pub fn at(deck: &OpenDeck, target: &Path) -> Self {
        Self {
            source: deck.root.path.clone(),
            folder: target
                .parent()
                .unwrap_or(Path::new(""))
                .display()
                .to_string(),
            name: target
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            copy: true,
            error: None,
        }
    }

    pub fn target(&self, messages: MessageCatalog) -> Result<PathBuf, String> {
        let name = Path::new(&self.name);
        if self.name.trim().is_empty() || name.file_name() != Some(name.as_os_str()) {
            return Err(messages.text(MessageId::NetlistSaveAsNameOnly));
        }
        let folder = Path::new(&self.folder);
        if !folder.is_absolute() || !folder.is_dir() {
            return Err(messages.text(MessageId::NetlistSaveAsChooseFolder));
        }
        let target = folder.join(name);
        if file_identity(&target) == file_identity(&self.source) {
            return Err(messages.text(MessageId::NetlistSaveAsSamePlace));
        }
        if target.is_dir() {
            return Err(messages.format(
                MessageId::NetlistSaveAsNameIsFolder,
                &[("name", &self.name)],
            ));
        }
        Ok(target)
    }
}

#[derive(Debug, Clone)]
pub struct Destination {
    pub source: PathBuf,
    pub target: PathBuf,
    pub exists: bool,
    identity: PathBuf,
    baseline: Option<[u8; 32]>,
}

#[derive(Debug, Clone)]
pub struct Review {
    pub files: Vec<Destination>,
    pub choice: Option<Links>,
    pub replace: bool,
    original: DeckFiles,
    dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
}

fn bytes_at(path: &Path, messages: MessageCatalog) -> Result<Option<[u8; 32]>, String> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(sha2::Sha256::digest(data).into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(unreadable(messages, &file_name(path), &error)),
    }
}

impl Review {
    /// The plan for saving `deck` as `target`; `own` names the files that
    /// show with it, the deck's own first.
    fn plan(
        chain: &IncludeSearchChain,
        deck: &DeckFiles,
        own: &[PathBuf],
        target: &Path,
        messages: MessageCatalog,
    ) -> Result<Self, String> {
        let target = target.to_owned();
        let old = file_identity(&deck.root.path);
        let source_dir = old
            .parent()
            .ok_or_else(|| messages.text(MessageId::NetlistSaveAsNoDeckFolder))?;
        let new_dir = target
            .parent()
            .ok_or_else(|| messages.text(MessageId::NetlistSaveAsChooseDestination))?;
        let edges = dependencies_with(chain, deck)?;
        let mut pairs = vec![(deck.root.path.clone(), target.clone())];
        let mut seen = HashSet::from([old.clone()]);
        let same_folder = file_identity(new_dir) == source_dir;
        let included = edges
            .iter()
            .map(|edge| file_identity(edge.resolved_path()))
            .collect::<Vec<_>>();
        // A file from outside the deck's folder is copied into this one, and
        // takes a number where a file there has its name.
        let outside = "dependencies";
        let mut taken = included
            .iter()
            .filter_map(|from| from.strip_prefix(source_dir).ok())
            .filter(|inside| {
                inside
                    .parent()
                    .is_some_and(|folder| same_name(&folder.to_string_lossy(), outside))
            })
            .map(file_name)
            .collect::<Vec<_>>();
        for from in included {
            if !seen.insert(from.clone()) {
                continue;
            }
            let relative = if let Ok(inside) = from.strip_prefix(source_dir) {
                inside.to_owned()
            } else {
                let name = unused_name(&file_name(&from), taken.iter());
                let relative = Path::new(outside).join(&name);
                taken.push(name);
                relative
            };
            let copy_folder = if same_folder {
                let mut name = target
                    .file_stem()
                    .ok_or_else(|| messages.text(MessageId::NetlistSaveAsChooseName))?
                    .to_owned();
                name.push("_files");
                new_dir.join(name)
            } else {
                new_dir.to_owned()
            };
            pairs.push((shown(&from), copy_folder.join(relative)));
        }
        for file in std::iter::once(&deck.root).chain(&deck.includes) {
            if file.pending_save.is_some() {
                return Err(messages.text(MessageId::NetlistSaveAsWaitForSave));
            }
            if file.dirty && own.contains(&file.path) && !seen.contains(&file_identity(&file.path))
            {
                return Err(messages.format(
                    MessageId::NetlistSaveAsUnrelatedEdits,
                    &[("name", &file.name())],
                ));
            }
        }
        let mut files = Vec::new();
        for (source, target) in pairs {
            let baseline = bytes_at(&target, messages)?;
            let exists = baseline.is_some() && file_identity(&source) != file_identity(&target);
            files.push(Destination {
                identity: destination_identity(&target, messages)?,
                source,
                target,
                exists,
                baseline,
            });
        }
        Ok(Self {
            files,
            choice: edges.is_empty().then_some(Links::Copy),
            replace: false,
            original: deck.clone(),
            dependencies: edges,
        })
    }

    pub fn replacements(&self) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .enumerate()
            .filter(|(i, f)| f.exists && (*i == 0 || self.choice == Some(Links::Copy)))
            .map(|(_, file)| file.target.as_path())
    }

    pub fn will_replace(&self) -> bool {
        self.replacements().next().is_some()
    }

    /// Rewrite the owner's own tokens from the last byte backwards. Keep
    /// authored quotes, comments and section selectors intact.
    fn rewrite(
        &self,
        owner: &Destination,
        file: &mut OpenFile,
        edges: &[(usize, usize)],
        messages: MessageCatalog,
    ) -> Result<(), String> {
        let mut changes = BTreeMap::new();
        for &(edge, place) in edges {
            let edge = &self.dependencies[edge];
            let place = &self.files[place];
            let link = if self.choice == Some(Links::Copy) {
                &place.target
            } else {
                &place.source
            };
            let base = owner
                .target
                .parent()
                .ok_or_else(|| messages.text(MessageId::NetlistSaveAsChooseDestination))?;
            let requested = edge.requested_path();
            if !Path::new(requested).is_absolute()
                && disk_join(base, requested).as_deref() == Some(link.as_path())
            {
                continue;
            }
            let link = link.strip_prefix(base).unwrap_or(link);
            let name = file_name(link);
            let mut value = link
                .to_str()
                .ok_or_else(|| {
                    messages.format(MessageId::NetlistSaveAsPathNotText, &[("name", &name)])
                })?
                .replace('\\', "/");
            if value.contains(['"', '\'']) {
                return Err(
                    messages.format(MessageId::NetlistSaveAsQuoteInPath, &[("name", &name)])
                );
            }
            let span = named_path_span(
                &file.text,
                edge.directive_line().saturating_sub(1),
                requested,
            )
            .ok_or_else(|| {
                messages.format(
                    MessageId::NetlistSaveAsLineNotRewritten,
                    &[
                        ("file", &file_name(&owner.source)),
                        ("requested", requested),
                    ],
                )
            })?;
            let quoted = file.text[..span.start].ends_with(['"', '\'']);
            if !quoted && value.contains(char::is_whitespace) {
                value = format!("\"{value}\"");
            }
            changes.insert(span.start, (span.end, value));
        }
        if !changes.is_empty() {
            let mut text = file.text.as_str().to_owned();
            for (start, (end, value)) in changes.into_iter().rev() {
                text.replace_range(start..end, &value);
            }
            file.edit(text);
        }
        Ok(())
    }

    fn publish(
        self,
        chain: &IncludeSearchChain,
        messages: MessageCatalog,
        cancel: &Cancel,
    ) -> Result<Published, JobError> {
        let deck = &self.original;
        if dependencies_with(chain, deck)? != self.dependencies {
            return Err(messages
                .text(MessageId::NetlistSaveAsIncludesChanged)
                .into());
        }
        if self.choice.is_none() {
            return Err(messages.text(MessageId::NetlistSaveAsCopyUnchosen).into());
        }
        if self.will_replace() && !self.replace {
            return Err(messages
                .text(MessageId::NetlistSaveAsReplaceUnanswered)
                .into());
        }
        let mut outputs = Vec::new();
        let mut next = deck.clone();
        let mut paths = HashSet::new();
        let mut remap = Vec::new();
        let mut rewritten = Vec::new();
        // Canonical paths may live on a network share. Resolve once per
        // file and edge rather than per pair of files.
        let sources: HashMap<_, _> = self
            .files
            .iter()
            .enumerate()
            .map(|(i, file)| (file_identity(&file.source), i))
            .collect();
        let tabs: HashMap<_, _> = deck
            .includes
            .iter()
            .enumerate()
            .map(|(i, file)| (file_identity(&file.path), i))
            .collect();
        let mut by_owner = vec![Vec::new(); self.files.len()];
        for (edge, dependency) in self.dependencies.iter().enumerate() {
            let moved = || messages.text(MessageId::NetlistSaveAsIncludeMoved);
            let owner = sources
                .get(&file_identity(dependency.owner_path()))
                .ok_or_else(moved)?;
            let place = sources
                .get(&file_identity(dependency.resolved_path()))
                .ok_or_else(moved)?;
            by_owner[*owner].push((edge, *place));
        }
        for (index, dest) in self.files.iter().enumerate() {
            let root = index == 0;
            let old = file_identity(&dest.source);
            cancel.check()?;
            let new = dest.identity.clone();
            if !root && (self.choice == Some(Links::Original) || old == new) {
                continue;
            }
            if !paths.insert(new.clone()) || sources.contains_key(&new) {
                return Err(messages
                    .format(
                        MessageId::NetlistSaveAsSharedTarget,
                        &[("path", &path_text(&dest.target))],
                    )
                    .into());
            }
            let tab = tabs.get(&old).copied();
            let mut file = if root {
                deck.root.clone()
            } else if let Some(i) = tab {
                deck.includes[i].clone()
            } else {
                read_file(&dest.source, messages)?
            };
            let before = file.text.revision();
            self.rewrite(dest, &mut file, &by_owner[index], messages)?;
            file.path.clone_from(&dest.target);
            if file.text.revision() != before {
                rewritten.push((!root).then(|| file.key()));
            }
            let data = file
                .encoding
                .encode(&file.line_ending.write(&file.text))
                .map_err(|error| not_saved(messages, &file.name(), &error))?;
            outputs.push(Output {
                path: dest.target.clone(),
                bytes: data,
                baseline: dest.baseline,
                identity: dest.identity.clone(),
            });
            file.disk_change = None;
            file.dirty = false;
            file.deleted = false;
            if root {
                next.root = file;
            } else if let Some(i) = tab {
                remap.push((next.includes[i].key(), file.key()));
                next.includes[i] = file;
            }
        }
        stage_and_publish(&outputs, messages, cancel)?;
        let written: HashMap<_, _> = outputs.iter().map(|o| (&o.path, &o.bytes)).collect();
        let DeckFiles { deck, includes } = &mut next;
        for file in std::iter::once(&mut deck.root).chain(includes.iter_mut()) {
            if let Some(bytes) = written.get(&file.path) {
                file.disk = Some(disk_stamp(&file.path, &file.text, bytes));
            }
        }
        Ok(Published {
            next: Box::new(next),
            remap,
            rewritten,
            stored: false,
        })
    }
}

impl Published {
    pub fn apply(
        self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        open_documents: &mut HashSet<WorkspaceDocumentId>,
        runs: &mut RunsState,
    ) -> String {
        let Self {
            next,
            remap,
            rewritten,
            stored,
        } = self;
        let next = *next;
        let name = next.root.name();
        relocate(model, next.id, &next.root.path);
        if stored {
            close_deck(model, netlist, open_documents, next.id);
            install_open_deck(model, netlist, open_documents, runs, next);
            return name;
        }
        super::super::netlist_document::move_edits(netlist, next.id, &remap, &rewritten);
        let tab = next.tab_id();
        for (old, new) in remap {
            if open_documents.remove(&WorkspaceDocumentId::NetlistDependency {
                root: tab,
                logical_identity: old,
            }) {
                open_documents.insert(WorkspaceDocumentId::NetlistDependency {
                    root: tab,
                    logical_identity: new,
                });
            }
        }
        let id = next.id;
        netlist.decks.put(next);
        show_deck(model, netlist, id);
        netlist.next_revision(&model.simulation.source.netlist_content);
        model.invalidate_source_evidence();
        name
    }
}

pub(super) struct Output {
    path: PathBuf,
    identity: PathBuf,
    bytes: Vec<u8>,
    baseline: Option<[u8; 32]>,
}

impl Output {
    pub(super) fn new(
        path: PathBuf,
        bytes: Vec<u8>,
        messages: MessageCatalog,
    ) -> Result<Self, String> {
        Ok(Self {
            identity: destination_identity(&path, messages)?,
            path,
            bytes,
            baseline: None,
        })
    }
}

/// The root is first in the plan and last to publish. Keep previous
/// versions alongside their files until every rename has succeeded.
pub(super) fn stage_and_publish(
    outputs: &[Output],
    messages: MessageCatalog,
    cancel: &Cancel,
) -> Result<(), JobError> {
    stage_and_publish_with(outputs, messages, cancel, |temp, target| {
        source_file::replace(temp, target)
    })
}

fn stage_and_publish_with(
    outputs: &[Output],
    messages: MessageCatalog,
    cancel: &Cancel,
    mut publish: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), JobError> {
    let _guard = hold_deck_files();
    let changed =
        |name: &str| messages.format(MessageId::NetlistSaveAsChangedOnDisk, &[("name", name)]);
    // Each staged file and backup is held open, locked, until it is renamed
    // over its destination or removed ([`source_file::create`]).
    let mut staged = Vec::new();
    let mut published = Vec::new();
    let result = (|| -> Result<(), JobError> {
        for Output {
            path,
            bytes,
            baseline,
            identity,
        } in outputs.iter().rev()
        {
            cancel.check()?;
            let name = file_name(path);
            if destination_identity(path, messages)? != *identity
                || bytes_at(path, messages)? != *baseline
            {
                return Err(changed(&name).into());
            }
            if let Ok(metadata) = std::fs::metadata(path)
                && metadata.permissions().readonly()
            {
                return Err(messages
                    .format(MessageId::NetlistSaveAsReadOnly, &[("name", &name)])
                    .into());
            }
            let parent = path
                .parent()
                .ok_or_else(|| messages.text(MessageId::NetlistSaveAsChooseDestination))?;
            std::fs::create_dir_all(parent).map_err(|error| {
                messages.format(
                    MessageId::NetlistFolderNotCreated,
                    &[("path", &path_text(parent)), ("error", &error.to_string())],
                )
            })?;
            source_file::clear_leftovers(path);
            let (temp, mut writer) = source_file::create(path, source_file::Purpose::Saving)
                .map_err(|(temp, error)| {
                    messages.format(
                        MessageId::NetlistSaveNotStaged,
                        &[
                            ("name", &name),
                            ("temporary", &path_text(&temp)),
                            ("error", &error.to_string()),
                        ],
                    )
                })?;
            let written = writer.write_all(bytes).and_then(|()| writer.sync_all());
            staged.push((
                path,
                temp,
                Some(writer),
                baseline,
                identity,
                <[u8; 32]>::from(sha2::Sha256::digest(bytes)),
            ));
            written.map_err(|error| not_saved(messages, &name, &error))?;
        }
        for (path, temp, writer, baseline, identity, digest) in &mut staged {
            let (path, baseline, identity, digest) = (*path, *baseline, *identity, *digest);
            cancel.check()?;
            let name = file_name(path);
            if destination_identity(path, messages)? != *identity
                || bytes_at(path, messages)? != *baseline
            {
                return Err(changed(&name).into());
            }
            let no_backup = |error: &dyn std::fmt::Display| {
                messages.format(
                    MessageId::NetlistSaveAsNoBackup,
                    &[("name", &name), ("error", &error.to_string())],
                )
            };
            let backup = if baseline.is_some() {
                let (backup, mut output) =
                    source_file::create(path, source_file::Purpose::BeforeSaveAs)
                        .map_err(|(_, error)| no_backup(&error))?;
                let saved = std::fs::File::open(path)
                    .and_then(|mut source| io::copy(&mut source, &mut output))
                    .and_then(|_| output.sync_all());
                if let Err(error) = saved {
                    drop(output);
                    let _ = std::fs::remove_file(&backup);
                    return Err(no_backup(&error).into());
                }
                // Read through its own handle: where locks hold, no other
                // handle reads a locked file.
                let copied = source_file::digest(&mut output).ok();
                if copied != *baseline || bytes_at(path, messages)? != *baseline {
                    drop(output);
                    let _ = std::fs::remove_file(&backup);
                    return Err(changed(&name).into());
                }
                Some((backup, output))
            } else {
                None
            };
            let replace = cancel.check().and_then(|()| {
                if destination_identity(path, messages)? != *identity {
                    return Err(changed(&name).into());
                }
                // The staged file is let go first: open, it could not take
                // the access list of the file it replaces.
                drop(writer.take());
                publish(temp, path).map_err(|error| {
                    messages
                        .format(
                            MessageId::NetlistFileNotWritten,
                            &[("path", &path_text(path)), ("error", &error.to_string())],
                        )
                        .into()
                })
            });
            if let Err(error) = replace {
                if let Some((backup, output)) = backup {
                    drop(output);
                    let _ = std::fs::remove_file(backup);
                }
                return Err(error);
            }
            ask_to_save(path);
            published.push((path, backup, digest, identity));
        }
        Ok(())
    })();
    if let Err(error) = result {
        // What the rollback leaves to review, said after why it was needed.
        let mut why = String::new();
        for (_, temp, writer, _, _, _) in staged {
            drop(writer);
            let _ = std::fs::remove_file(temp);
        }
        for (path, backup, digest, identity) in published.into_iter().rev() {
            // Never roll back over a third party's newer edit. Preserve
            // the pre-save copy and say exactly which file needs review.
            if destination_identity(path, messages).as_ref() != Ok(identity)
                || bytes_at(path, messages) != Ok(Some(digest))
            {
                why.push('\n');
                why.push_str(&messages.format(
                    MessageId::NetlistSaveAsRollbackKept,
                    &[("path", &path_text(path))],
                ));
                if let Some((backup, _)) = &backup {
                    why.push(' ');
                    why.push_str(&messages.format(
                        MessageId::NetlistSaveAsBackupAt,
                        &[("path", &path_text(backup))],
                    ));
                }
                continue;
            }
            let backup = backup.map(|(backup, output)| {
                drop(output);
                backup
            });
            let restore = match &backup {
                Some(backup) => source_file::replace(backup, path),
                None => std::fs::remove_file(path),
            };
            if let Err(error) = restore {
                let (path, error) = (path_text(path), error.to_string());
                let arguments = [("path", path.as_str()), ("error", error.as_str())];
                why.push('\n');
                match &backup {
                    Some(backup) => {
                        why.push_str(
                            &messages.format(MessageId::NetlistSaveAsNotPutBack, &arguments),
                        );
                        why.push(' ');
                        why.push_str(&messages.format(
                            MessageId::NetlistSaveAsBackupAt,
                            &[("path", &path_text(backup))],
                        ));
                    }
                    None => why
                        .push_str(&messages.format(MessageId::NetlistSaveAsNotRemoved, &arguments)),
                }
            }
        }
        return Err(if why.is_empty() {
            error
        } else {
            JobError::Failed(error.text(messages) + &why)
        });
    }
    for (_, backup, _, _) in published {
        if let Some((backup, output)) = backup {
            drop(output);
            let _ = std::fs::remove_file(backup);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages() -> MessageCatalog {
        MessageCatalog::new(Default::default())
    }

    #[test]
    fn a_cancelled_pick_is_told_apart_by_its_kind() {
        // A job cancelled before it ran ends as a cancel, and Save As takes
        // it as one.
        super::super::read_decks_away_here();
        let held = super::super::jobs::hold_next_file_task();
        let job = Job::start(|_| Ok(Outcome::Picker)).unwrap();
        job.cancel();
        drop(held);
        let outcome = loop {
            if let Some(outcome) = job.poll() {
                break outcome;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        assert!(matches!(outcome, Err(JobError::Cancelled)));
        assert!(cancelled(&outcome, job.cancelled()));
        // A failure is told as one, even in the very words of a cancel.
        let worded = JobError::Cancelled.text(messages());
        assert!(!cancelled(&Err(JobError::Failed(worded)), true));
        // A question the job came back with after a cancel is not asked.
        assert!(cancelled(&Ok(Outcome::Picker), true));
        assert!(!cancelled(&Ok(Outcome::Picker), false));
    }

    #[test]
    fn storage_full_at_every_replace_restores_backups_and_removes_new_files() {
        let folder = std::env::temp_dir().join(format!("rspice-save-as-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let mut outputs = Vec::new();
        for (i, name) in ["root.cir", "second.inc", "new.inc", "first.inc"]
            .iter()
            .enumerate()
        {
            let path = folder.join(name);
            if i != 2 {
                std::fs::write(&path, b"old").unwrap();
            }
            let mut output = Output::new(path.clone(), b"new".to_vec(), messages()).unwrap();
            output.baseline = bytes_at(&path, messages()).unwrap();
            outputs.push(output);
        }
        for target in &outputs {
            let error =
                stage_and_publish_with(&outputs, messages(), &Cancel::default(), |temp, dest| {
                    if *dest == target.path {
                        return Err(io::ErrorKind::StorageFull.into());
                    }
                    std::fs::rename(temp, dest)
                })
                .unwrap_err()
                .text(messages());
            assert!(
                error.contains(&target.path.display().to_string()),
                "{error}"
            );
            for output in &outputs {
                assert_eq!(bytes_at(&output.path, messages()).unwrap(), output.baseline);
            }
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn rollback_keeps_an_external_edit_and_reports_the_previous_version() {
        let folder = std::env::temp_dir().join(format!("rspice-save-as-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let dependency = folder.join("model.inc");
        std::fs::write(&dependency, b"original").unwrap();
        let mut output =
            Output::new(dependency.clone(), b"published".to_vec(), messages()).unwrap();
        output.baseline = bytes_at(&dependency, messages()).unwrap();
        let root = folder.join("main.cir");
        let outputs = [
            Output::new(root.clone(), vec![], messages()).unwrap(),
            output,
        ];
        let error =
            stage_and_publish_with(&outputs, messages(), &Cancel::default(), |temp, dest| {
                if *dest == root {
                    std::fs::write(&dependency, b"external")?;
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                std::fs::rename(temp, dest)
            })
            .unwrap_err()
            .text(messages());
        let backup = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                name.starts_with(".model.inc.") && name.ends_with(".before-save-as")
            })
            .expect("the backup is kept");
        for path in [&dependency, &root, &backup] {
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
        assert_eq!(std::fs::read(&dependency).unwrap(), b"external");
        assert_eq!(std::fs::read(backup).unwrap(), b"original");
        assert!(!root.exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
