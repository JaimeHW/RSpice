//! Verilog-A sources kept in files on disk.
//!
//! A source kept in files names its main file; every file its includes
//! reach is read from disk the way a compile reads it: beside the file that
//! includes it, then from each include folder of its build settings, then
//! from the compiler's standard headers. Each file is held in the bundle by
//! its whole path (see [`disk_logical_path`]), so an include resolves
//! between the held files exactly as it resolves between the files on disk.
//!
//! The text a bundle holds is what was last read, with any edit not yet
//! saved, and the digest of what was last read is kept with it: a text that
//! is not that is an unsaved edit, whichever session made it. Reading again
//! takes the disk's text for every file without an unsaved edit, and keeps
//! the edit where there is one. A save writes each file whose text is not
//! the disk's, and refuses one that changed on disk since it was read rather
//! than write over that change.
//!
//! A library kept in a folder of its own holds its sources as text in its
//! own files, so none of them is read or written here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::state::project_sources::{
    ProjectSourceBundle, ProjectSourceDiskText, ProjectSourceRegistry, disk_logical_path,
    source_text_digest,
};
use rspice_design::deck::{TextEncoding, UnencodableCharacter};
use rspice_simulation::netlist_preparation::include_folder_from;
use rspice_vocabulary::product::ContentDigest;

use super::include_folders::stored_source_include_path;
use super::replaced_files::write_file;

/// How one include of a source kept in files resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskInclude {
    /// A file of the source, by its logical path.
    Found(String),
    /// A standard header the compiler supplies.
    BuiltIn,
    /// A file that is there and could not be read, and why.
    Unreadable(PathBuf, String),
    /// Nowhere: each place it was looked for, in order.
    Missing(Vec<PathBuf>),
}

/// One `` `include `` of a file of a source kept in files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskIncludeLine {
    /// The logical path of the file that writes it.
    pub including: String,
    /// The name it asks for, as written.
    pub requested: String,
    pub include: DiskInclude,
}

/// A source's files as read from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskClosure {
    /// The main file's logical path and text.
    pub root: (String, String),
    /// Every other file the includes reach, by logical path, with its text,
    /// in the order the includes reach them.
    pub files: Vec<(String, String)>,
    /// For each file, the file whose include first reached it.
    pub edges: Vec<(String, String)>,
    /// What each file was found to hold on disk.
    pub disk: BTreeMap<String, ProjectSourceDiskText>,
    /// Every include, in the order the preprocessor reaches it.
    pub includes: Vec<DiskIncludeLine>,
}

/// Read the source whose main file is `root`, its includes looked for in
/// `include_folders` after beside the including file, and its conditionals
/// read under `defines` less `undefines`. A file `held` answers for keeps
/// that text, an edit not yet saved, and what was known of the file then;
/// every other file is read from disk.
///
/// Refused, in the reader's words, when the main file cannot be read.
pub fn read_disk_closure(
    root: &Path,
    include_folders: &[PathBuf],
    defines: &[(String, String)],
    undefines: &[String],
    held: &dyn Fn(&str) -> Option<(String, ProjectSourceDiskText)>,
) -> Result<DiskClosure, String> {
    let root_logical = disk_logical_path(&root.to_string_lossy())
        .ok_or_else(|| format!("{} is not a whole path.", root.display()))?;
    let provider = DiskFiles {
        include_folders,
        held,
        read: std::cell::RefCell::new(BTreeMap::new()),
        includes: std::cell::RefCell::new(Vec::new()),
    };
    let root_text = provider
        .text(root)
        .map_err(|error| format!("{} could not be read: {error}", root.display()))?;
    let mut preprocessor = rspice_veriloga::Preprocessor::new();
    for (name, value) in defines {
        preprocessor.define(
            name.clone(),
            rspice_veriloga::preprocessor::MacroDef::simple(value.clone()),
        );
    }
    for name in undefines {
        preprocessor.undefine(name);
    }
    // A failure past the main file, a macro say, is the compile's to state;
    // the files the walk reached are read all the same.
    let _ = preprocessor.preprocess_provider_root(&provider, root);
    let includes = provider.includes.into_inner();
    let read = provider.read.into_inner();
    let mut closure = DiskClosure {
        root: (root_logical.clone(), root_text),
        files: Vec::new(),
        edges: Vec::new(),
        disk: BTreeMap::new(),
        includes: Vec::new(),
    };
    let key = |path: &str| path.to_lowercase();
    for line in includes {
        if let DiskInclude::Found(logical) = &line.include
            && key(logical) != key(&root_logical)
            && !closure
                .files
                .iter()
                .any(|(held, _)| key(held) == key(logical))
            && let Some((_, text, _)) = read.get(&key(logical))
        {
            closure.files.push((logical.clone(), text.clone()));
            closure
                .edges
                .push((line.including.clone(), logical.clone()));
        }
        closure.includes.push(line);
    }
    for (logical, _, file) in read.into_values() {
        closure.disk.insert(logical, file);
    }
    Ok(closure)
}

/// The files a walk has read, as the preprocessor's include provider.
struct DiskFiles<'a> {
    include_folders: &'a [PathBuf],
    held: &'a dyn Fn(&str) -> Option<(String, ProjectSourceDiskText)>,
    /// By folded logical path: the logical path, the text, and what the
    /// file holds.
    read: std::cell::RefCell<BTreeMap<String, (String, String, ProjectSourceDiskText)>>,
    includes: std::cell::RefCell<Vec<DiskIncludeLine>>,
}

impl DiskFiles<'_> {
    /// The text of the file at `path`: what `held` keeps of it, else what
    /// disk holds now. A held edit keeps the digest it was made over, so a
    /// save still tells a change made on disk since.
    fn text(&self, path: &Path) -> Result<String, String> {
        let logical = disk_logical_path(&path.to_string_lossy())
            .ok_or_else(|| format!("{} is not a whole path.", path.display()))?;
        if let Some((_, text, _)) = self.read.borrow().get(&logical.to_lowercase()) {
            return Ok(text.clone());
        }
        let (text, disk) = match (self.held)(&logical) {
            Some((text, known)) => {
                let disk = known.found(source_text_digest(&text), disk_digest(path));
                (text, disk)
            }
            None => {
                let (text, _) = read_text(path).map_err(|error| error.to_string())?;
                let disk = ProjectSourceDiskText::holding(source_text_digest(&text));
                (text, disk)
            }
        };
        self.read
            .borrow_mut()
            .insert(logical.to_lowercase(), (logical, text.clone(), disk));
        Ok(text)
    }

    fn document(&self, path: &Path, text: String) -> rspice_veriloga::SourceDocument {
        rspice_veriloga::SourceDocument::provided(path.to_path_buf(), text)
    }

    /// An empty file in the place of one that could not be read, so the walk
    /// goes on and every such file is listed, not only the first.
    fn stand_in(
        &self,
        including: String,
        requested: &str,
        include: DiskInclude,
    ) -> rspice_veriloga::SourceDocument {
        let mut includes = self.includes.borrow_mut();
        let name = format!("\0missing/{}", includes.len());
        includes.push(DiskIncludeLine {
            including,
            requested: requested.to_owned(),
            include,
        });
        rspice_veriloga::SourceDocument::provided(name, String::new())
    }
}

impl rspice_veriloga::SourceProvider for DiskFiles<'_> {
    fn load_root(
        &self,
        requested: &Path,
    ) -> Result<rspice_veriloga::SourceDocument, rspice_veriloga::PreprocessorError> {
        let text = self.text(requested).map_err(|error| {
            rspice_veriloga::PreprocessorError::new(error, Some(requested.to_path_buf()), 0)
        })?;
        Ok(self.document(requested, text))
    }

    fn resolve_include(
        &self,
        including_file: Option<&Path>,
        _include_paths: &[PathBuf],
        requested: &str,
    ) -> Result<Option<rspice_veriloga::SourceDocument>, rspice_veriloga::PreprocessorError> {
        let including = including_file
            .and_then(|path| disk_logical_path(&path.to_string_lossy()))
            .unwrap_or_default();
        let requested_path = Path::new(requested);
        let beside = including_file
            .and_then(Path::parent)
            .map(|folder| folder.join(requested_path));
        let places: Vec<PathBuf> = if requested_path.is_absolute() {
            vec![requested_path.to_path_buf()]
        } else {
            beside
                .into_iter()
                .chain(
                    self.include_folders
                        .iter()
                        .map(|folder| folder.join(requested_path)),
                )
                .collect()
        };
        for place in &places {
            let held = disk_logical_path(&place.to_string_lossy())
                .is_some_and(|logical| (self.held)(&logical).is_some());
            if !held && !place.is_file() {
                continue;
            }
            // The first file there is the one a compile takes, so one that
            // cannot be read is not passed over for another of its name.
            let text = self.text(place).and_then(|text| {
                disk_logical_path(&place.to_string_lossy())
                    .map(|logical| (logical, text))
                    .ok_or_else(|| format!("{} is not a whole path.", place.display()))
            });
            let (logical, text) = match text {
                Ok(read) => read,
                Err(why) => {
                    let include = DiskInclude::Unreadable(place.clone(), why);
                    return Ok(Some(self.stand_in(including, requested, include)));
                }
            };
            self.includes.borrow_mut().push(DiskIncludeLine {
                including,
                requested: requested.to_owned(),
                include: DiskInclude::Found(logical),
            });
            return Ok(Some(self.document(place, text)));
        }
        // Declining hands the name to the standard headers.
        if rspice_veriloga::stdlib::builtin_include_document(requested).is_some() {
            self.includes.borrow_mut().push(DiskIncludeLine {
                including,
                requested: requested.to_owned(),
                include: DiskInclude::BuiltIn,
            });
            return Ok(None);
        }
        Ok(Some(self.stand_in(
            including,
            requested,
            DiskInclude::Missing(places),
        )))
    }
}

/// The text of the file at `path` and the encoding it is stored in, told
/// from its bytes as a deck's is.
fn read_text(path: &Path) -> std::io::Result<(String, TextEncoding)> {
    TextEncoding::decode(&std::fs::read(path)?)
}

/// The encoding the file at `path` is stored in; UTF-8 for a file not there.
fn disk_encoding(path: &Path) -> TextEncoding {
    read_text(path).map_or(TextEncoding::Utf8, |(_, encoding)| encoding)
}

/// The digest of the text the file at `path` holds now, or none when there
/// is no file to read there.
fn disk_digest(path: &Path) -> Option<ContentDigest> {
    let bytes = std::fs::read(path).ok()?;
    Some(TextEncoding::decode(&bytes).map_or_else(
        |_| source_text_digest(&String::from_utf8_lossy(&bytes)),
        |(text, _)| source_text_digest(&text),
    ))
}

/// Each file with an edit not saved yet that its encoding on disk cannot
/// hold, with the first character it has no bytes for.
pub fn source_files_outside_encoding(
    sources: &ProjectSourceRegistry,
) -> Vec<(PathBuf, UnencodableCharacter)> {
    let mut files: Vec<(PathBuf, UnencodableCharacter)> = Vec::new();
    for bundle in sources.iter_bundles() {
        for (logical, text) in bundle.unsaved_disk_files() {
            if !text.is_ascii()
                && let Some(path) = bundle.disk_path(logical)
                && !files.iter().any(|(listed, _)| *listed == path)
                && let Some(character) = disk_encoding(&path).unencodable(text)
            {
                files.push((path, character));
            }
        }
    }
    files
}

/// Store what the file at `path` holds as UTF-8 from now on.
pub fn keep_source_file_as_utf8(path: &Path) -> Result<(), String> {
    read_text(path)
        .and_then(|(text, _)| write_file(path, text))
        .map_err(|error| format!("{} could not be written: {error}", path.display()))
}

/// The include folders of `bundle`'s build settings as folders on disk: a
/// relative one from the main file's folder.
pub fn disk_include_folders(bundle: &ProjectSourceBundle, root: &Path) -> Vec<PathBuf> {
    let folder = root.parent().unwrap_or_else(|| Path::new(""));
    profile_of(bundle)
        .map(|profile| {
            profile
                .include_paths
                .iter()
                .map(|path| include_folder_from(folder, Path::new(path)))
                .collect()
        })
        .unwrap_or_default()
}

/// Store each include folder of `bundle`'s build settings that is named by
/// its whole path from the folder of the main file `root` where
/// [`stored_source_include_path`] can.
pub fn store_include_folders_from(
    bundle: &mut ProjectSourceBundle,
    root: &Path,
    project_folder: Option<&Path>,
) -> Result<(), String> {
    let Some(path) = bundle.build_profile_path().map(str::to_owned) else {
        return Ok(());
    };
    let Some(mut profile) = profile_of(bundle) else {
        return Ok(());
    };
    for folder in &mut profile.include_paths {
        if Path::new(folder).is_absolute() {
            *folder = stored_source_include_path(Path::new(folder), root.parent(), project_folder)
                .display()
                .to_string();
        }
    }
    bundle
        .replace_file_content(&path, profile.to_toml()?)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn profile_of(
    bundle: &ProjectSourceBundle,
) -> Option<rspice_simulation::project_veriloga::build_profile::VerilogABuildProfile> {
    rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile(bundle)
        .ok()
        .map(|resolved| resolved.profile)
}

/// Read again from disk each source of `sources` kept in files, the
/// project's folder being `project_folder`. A file with an edit not yet
/// saved keeps its text, in the session that made the edit and in every
/// later one that opens it: a recovered project's edits are its reader's.
pub fn read_source_files(
    sources: &mut ProjectSourceRegistry,
    project_folder: Option<&Path>,
) -> SourceFilesRead {
    let before: Vec<_> = sources
        .iter_bundles()
        .filter(|bundle| bundle.file().is_some())
        .map(|bundle| (bundle.id(), bundle.revision()))
        .collect();
    let mut read = SourceFilesRead::default();
    for (id, _) in &before {
        match read_source(sources, *id, project_folder) {
            Ok((_, unread)) => read.problems.extend(unread),
            Err(problem) => read.problems.push(problem),
        }
    }
    // A file two sources hold is read with the first of them, so which of
    // them changed is known once every one is read.
    read.changed = changed_since(sources, before);
    read
}

/// Which of the sources of `before` have another revision now.
fn changed_since(
    sources: &ProjectSourceRegistry,
    before: Vec<(
        crate::state::ProjectSourceId,
        rspice_vocabulary::product::ObjectRevision,
    )>,
) -> Vec<crate::state::ProjectSourceId> {
    before
        .into_iter()
        .filter(|(id, revision)| {
            sources
                .get_bundle(*id)
                .is_some_and(|bundle| bundle.revision() != *revision)
        })
        .map(|(id, _)| id)
        .collect()
}

/// A file of a source changed on disk while an edit of it is not saved yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedSourceFile {
    /// A source that holds the file. Every other that does holds the same
    /// text of it.
    pub source: crate::state::ProjectSourceId,
    pub logical_path: String,
    pub path: PathBuf,
}

/// Look on disk at each file with an edit not saved yet, and note there
/// what it holds. Returns each one changed since the text its edit was made
/// of, once, whichever sources hold it.
pub fn source_files_changed_on_disk(sources: &mut ProjectSourceRegistry) -> Vec<ChangedSourceFile> {
    let mut files: Vec<ChangedSourceFile> = Vec::new();
    for bundle in sources.iter_bundles() {
        for (logical, _) in bundle.unsaved_disk_files() {
            if !files
                .iter()
                .any(|file| crate::state::project_source_paths_equal(&file.logical_path, logical))
                && let Some(path) = bundle.disk_path(logical)
            {
                files.push(ChangedSourceFile {
                    source: bundle.id(),
                    logical_path: logical.to_owned(),
                    path,
                });
            }
        }
    }
    files.retain(|file| sources.note_disk_text(&file.logical_path, disk_digest(&file.path)));
    files
}

/// Take what the disk holds of the file at `logical_path` of the source
/// `id` in place of its edit not saved yet, in every source that holds the
/// file. A file that cannot be read leaves the edit as it was. Returns the
/// sources that changed.
pub fn reload_source_file(
    sources: &mut ProjectSourceRegistry,
    id: crate::state::ProjectSourceId,
    logical_path: &str,
    project_folder: Option<&Path>,
) -> Result<Vec<crate::state::ProjectSourceId>, String> {
    if let Some(path) = sources
        .get_bundle(id)
        .and_then(|bundle| bundle.disk_path(logical_path))
    {
        std::fs::read(&path)
            .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
    }
    let before = sources
        .iter_bundles()
        .map(|bundle| (bundle.id(), bundle.revision()))
        .collect();
    let mut reloaded = sources.clone();
    reloaded.give_up_edit(logical_path);
    read_source_file(&mut reloaded, id, project_folder)?;
    *sources = reloaded;
    Ok(changed_since(sources, before))
}

/// What reading the sources kept in files again found.
#[derive(Debug, Default)]
pub struct SourceFilesRead {
    /// The sources whose text or files changed.
    pub changed: Vec<crate::state::ProjectSourceId>,
    /// What could not be read, a sentence for each file.
    pub problems: Vec<String>,
}

/// [`read_source_files`] for the one source `id`. Returns whether it
/// changed.
pub fn read_source_file(
    sources: &mut ProjectSourceRegistry,
    id: crate::state::ProjectSourceId,
    project_folder: Option<&Path>,
) -> Result<bool, String> {
    read_source(sources, id, project_folder).map(|(changed, _)| changed)
}

/// Read the source `id` again: whether it changed, and what is said of each
/// included file that is there and could not be read.
fn read_source(
    sources: &mut ProjectSourceRegistry,
    id: crate::state::ProjectSourceId,
    project_folder: Option<&Path>,
) -> Result<(bool, Vec<String>), String> {
    let Some(root) = sources
        .get_bundle(id)
        .and_then(|bundle| bundle.file_path(project_folder))
    else {
        return Ok((false, Vec::new()));
    };
    sources.follow_moved_project(id, &root);
    // An edit made through another source that holds the same file is an edit
    // of this one's: the one here comes last, and is the one kept.
    let edits = sources
        .iter_bundles()
        .filter(|bundle| bundle.id() != id)
        .chain(sources.get_bundle(id))
        .flat_map(|bundle| {
            bundle
                .unsaved_disk_files()
                .into_iter()
                .map(|(logical, text)| {
                    (
                        logical.to_lowercase(),
                        (text.to_owned(), bundle.disk_text(logical)),
                    )
                })
        })
        .collect();
    let read = read_source_file_over(sources, id, &root, &edits)?;
    sources
        .share_read_files(id)
        .map_err(|error| error.to_string())?;
    Ok(read)
}

/// Read the source `id`, whose main file is `root`, from disk, `edits`
/// keeping by folded logical path the text of each file named there. As
/// [`read_source`] returns.
fn read_source_file_over(
    sources: &mut ProjectSourceRegistry,
    id: crate::state::ProjectSourceId,
    root: &Path,
    edits: &BTreeMap<String, (String, ProjectSourceDiskText)>,
) -> Result<(bool, Vec<String>), String> {
    let Some(bundle) = sources.get_bundle(id) else {
        return Ok((false, Vec::new()));
    };
    let folders = disk_include_folders(bundle, root);
    let profile = profile_of(bundle);
    let defines: Vec<(String, String)> = profile
        .iter()
        .flat_map(|profile| &profile.preprocessor.defines)
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let undefines: Vec<String> = profile
        .map(|profile| profile.preprocessor.undefines)
        .unwrap_or_default();
    let held = |logical: &str| edits.get(&logical.to_lowercase()).cloned();
    let unsaved: Vec<_> = bundle
        .unsaved_disk_files()
        .into_iter()
        .filter(|(logical, _)| edits.contains_key(&logical.to_lowercase()))
        .filter_map(|(logical, text)| {
            Some((
                logical.to_owned(),
                source_text_digest(text),
                bundle.disk_text(logical),
                bundle.disk_path(logical)?,
            ))
        })
        .collect();
    let mut closure = read_disk_closure(root, &folders, &defines, &undefines, &held)?;
    // A file with an unsaved edit that no include reaches any more stays
    // held until it is saved or its edit is given up.
    for (logical, digest, disk, path) in unsaved {
        if !closure
            .disk
            .keys()
            .any(|read| read.to_lowercase() == logical.to_lowercase())
        {
            let found = disk.found(digest, disk_digest(&path));
            closure.disk.insert(logical, found);
        }
    }
    let unread = closure
        .includes
        .iter()
        .filter_map(|line| match &line.include {
            DiskInclude::Unreadable(path, why) => {
                Some(format!("{} could not be read: {why}", path.display()))
            }
            _ => None,
        })
        .collect();
    sources
        .replace_bundle_from_disk(id, closure.root, closure.files, closure.edges, closure.disk)
        .map(|changed| (changed, unread))
        .map_err(|error| error.to_string())
}

/// Write each file of `sources` kept in files whose text is not the disk's.
/// A file changed on disk since it was read is not written over: the save
/// is refused, naming it, and nothing is written.
///
/// Returns the files written, by source and logical path, with the digest
/// each now has on disk.
pub fn write_source_files(
    sources: &mut ProjectSourceRegistry,
) -> Result<Vec<(crate::state::ProjectSourceId, String, ContentDigest)>, String> {
    let mut written = Vec::new();
    // Every file is looked at before any is written, so a refusal leaves
    // the disk as it was. A file that already holds the text to write is no
    // conflict: a save that stopped part way wrote it. One that is gone is
    // written again.
    let mut refusals: Vec<String> = source_files_changed_on_disk(sources)
        .into_iter()
        .map(|file| {
            format!(
                "{} changed on disk after you began to edit it. Open the file and choose which \
                 text to keep, then save again.",
                file.path.display()
            )
        })
        .collect();
    let mut unsaved: Vec<UnsavedFile> = Vec::new();
    for bundle in sources.iter_bundles() {
        for (logical, text) in bundle.unsaved_disk_files() {
            let Some(path) = bundle.disk_path(logical) else {
                continue;
            };
            let holder = (bundle.id(), logical.to_owned());
            match unsaved
                .iter_mut()
                .find(|file| file.logical == logical.to_lowercase())
            {
                Some(file) => {
                    file.two_texts |= file.text != text;
                    file.holders.push(holder);
                }
                None => unsaved.push(UnsavedFile {
                    logical: logical.to_lowercase(),
                    path,
                    text: text.to_owned(),
                    two_texts: false,
                    holders: vec![holder],
                }),
            }
        }
    }
    for file in &unsaved {
        if file.two_texts {
            refusals.push(format!(
                "Two cells hold different unsaved text for {}. Nothing was saved over it. Edit \
                 the file in either cell, and both hold that text.",
                file.path.display()
            ));
        }
    }
    if !refusals.is_empty() {
        return Err(refusals.join(" "));
    }
    for file in unsaved {
        // In the encoding the file has now, so saving converts none.
        let written_now = disk_encoding(&file.path)
            .encode(&file.text)
            .map_err(|error| error.to_string())
            .and_then(|bytes| write_file(&file.path, bytes).map_err(|error| error.to_string()));
        if let Err(error) = written_now {
            refusals.push(format!(
                "{} could not be written: {error}",
                file.path.display()
            ));
            continue;
        }
        let digest = source_text_digest(&file.text);
        written.extend(
            file.holders
                .into_iter()
                .map(|(id, logical)| (id, logical, digest)),
        );
    }
    for (id, logical, digest) in &written {
        sources.record_disk_text(*id, logical, *digest);
    }
    if refusals.is_empty() {
        Ok(written)
    } else {
        Err(refusals.join(" "))
    }
}

/// One file with an edit to save, and every source that holds it.
struct UnsavedFile {
    /// Its folded logical path, one for one file whichever source holds it.
    logical: String,
    path: PathBuf,
    text: String,
    /// Whether two sources hold different unsaved text for it.
    two_texts: bool,
    holders: Vec<(crate::state::ProjectSourceId, String)>,
}

/// Keep `bundle` in files from now on: in the file at `path` when one is
/// given, the file an import read it from; else in a new file in
/// `project_folder` named as its main file is, its text written there now.
/// The files its includes reach are then read from disk. A project with no
/// folder keeps the source as text in the project. A file made here is
/// removed again when the source cannot be kept in it.
pub fn keep_bundle_in_file(
    bundle: &mut ProjectSourceBundle,
    path: Option<&Path>,
    project_folder: Option<&Path>,
) -> Result<(), String> {
    if let Some(path) = path {
        return read_bundle_from_file(bundle, path, project_folder);
    }
    let Some(folder) = project_folder else {
        return Ok(());
    };
    let root = bundle.root();
    let name = root
        .logical_path()
        .rsplit('/')
        .next()
        .unwrap_or(root.logical_path());
    let path = free_path(folder, name);
    write_file(&path, root.content())
        .map_err(|error| format!("{} could not be written: {error}", path.display()))?;
    read_bundle_from_file(bundle, &path, project_folder).inspect_err(|_| {
        let _ = std::fs::remove_file(&path);
    })
}

/// Keep `bundle` in the file at `path`, its text and that of the files its
/// includes reach read from disk.
fn read_bundle_from_file(
    bundle: &mut ProjectSourceBundle,
    path: &Path,
    project_folder: Option<&Path>,
) -> Result<(), String> {
    let id = bundle.id();
    let mut single = ProjectSourceRegistry::default();
    single
        .insert_bundle(bundle.clone())
        .map_err(|error| error.to_string())?;
    single.set_bundle_file(id, Some(path), project_folder);
    // The file's text is what the source is made from, whatever text the
    // bundle was made with.
    let path = single
        .get_bundle(id)
        .and_then(|bundle| bundle.file_path(project_folder))
        .unwrap_or_else(|| path.to_path_buf());
    read_source_file_over(&mut single, id, &path, &BTreeMap::new())?;
    *bundle = single
        .remove_bundle(id)
        .ok_or_else(|| "The source went while it was read.".to_owned())?;
    Ok(())
}

/// Write a new file at `path` holding `text`, never over a file already
/// there, and return the digest a source records of it.
pub fn write_new_source_file(path: &Path, text: &str) -> Result<ContentDigest, String> {
    use std::io::Write;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("{} could not be made: {error}", folder.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                format!(
                    "{} is already there, and nothing is written over it. Choose another name.",
                    path.display()
                )
            } else {
                format!("{} could not be written: {error}", path.display())
            }
        })?;
    file.write_all(text.as_bytes())
        .map_err(|error| format!("{} could not be written: {error}", path.display()))?;
    Ok(source_text_digest(text))
}

/// `name` in `folder`, or, when a file has that name already, the first
/// of `stem_1.ext`, `stem_2.ext`, … no file has.
fn free_path(folder: &Path, name: &str) -> PathBuf {
    let first = folder.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, extension) = name
        .rsplit_once('.')
        .map_or((name, None), |(stem, extension)| (stem, Some(extension)));
    (1..)
        .map(|index| {
            folder.join(match extension {
                Some(extension) => format!("{stem}_{index}.{extension}"),
                None => format!("{stem}_{index}"),
            })
        })
        .find(|path| !path.exists())
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ProjectSourceOwner, ProjectSourceRegistry};

    /// A folder of its own under the system's temporary folder, emptied.
    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir()
            .join(format!("rspice-veriloga-disk-{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("the folder is made");
        folder
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folder is made");
        std::fs::write(path, text).expect("the file is written");
    }

    const MAIN: &str = "`include \"disciplines.vams\"\n`include \"params.inc\"\n`include \"shared.inc\"\n`include \"absent.inc\"\nmodule amp(a, b);\n  inout a, b;\n  electrical a, b;\n  analog I(a, b) <+ `GAIN * V(a, b);\nendmodule\n";

    /// A source kept in `main.va` of a folder, with one include beside it
    /// and one in an include folder elsewhere.
    fn kept_source(
        name: &str,
    ) -> (
        PathBuf,
        ProjectSourceRegistry,
        crate::state::ProjectSourceId,
    ) {
        let project = folder(name);
        write(&project.join("main.va"), MAIN);
        write(&project.join("params.inc"), "`define GAIN 2\n");
        write(
            &project
                .join("..")
                .join(format!("{name}-headers"))
                .join("shared.inc"),
            "// shared\n",
        );
        let profile = format!(
            "schema = \"rspice.veriloga-build/v1\"\ninclude_paths = [\"../{name}-headers\"]\n\n[package]\nname = \"amp\"\nversion = \"1.0.0\"\n"
        );
        let mut bundle = ProjectSourceBundle::try_new_with_build_profile(
            ProjectSourceOwner::cell_view(crate::state::CellViewRef::new("lib", "amp", "veriloga")),
            "main.va",
            MAIN,
            [
                crate::state::ProjectSourceFile::try_new(".rspice/veriloga-build.toml", profile)
                    .expect("the profile is a file"),
            ],
            [crate::state::ProjectSourceDependency::try_new(
                "main.va",
                ".rspice/veriloga-build.toml",
            )
            .expect("the profile is reached")],
            Some(".rspice/veriloga-build.toml".to_owned()),
        )
        .expect("the source is made");
        keep_bundle_in_file(&mut bundle, Some(&project.join("main.va")), Some(&project))
            .expect("the source is kept in its file");
        let id = bundle.id();
        let mut sources = ProjectSourceRegistry::default();
        sources.insert_bundle(bundle).expect("the source is held");
        (project, sources, id)
    }

    #[test]
    fn includes_resolve_beside_the_file_then_from_include_folders_then_the_standard_headers() {
        let project = folder("resolve");
        write(&project.join("main.va"), MAIN);
        write(&project.join("params.inc"), "`define GAIN 2\n");
        let headers = folder("resolve-headers");
        write(&headers.join("shared.inc"), "// shared\n");
        let closure = read_disk_closure(
            &project.join("main.va"),
            std::slice::from_ref(&headers),
            &[],
            &[],
            &|_| None,
        )
        .expect("the main file is read");
        let resolved: Vec<_> = closure
            .includes
            .iter()
            .map(|line| (line.requested.as_str(), &line.include))
            .collect();
        let found = |path: &Path| {
            DiskInclude::Found(disk_logical_path(&path.to_string_lossy()).expect("a whole path"))
        };
        assert_eq!(
            resolved,
            [
                ("disciplines.vams", &DiskInclude::BuiltIn),
                ("params.inc", &found(&project.join("params.inc"))),
                ("shared.inc", &found(&headers.join("shared.inc"))),
                (
                    "absent.inc",
                    &DiskInclude::Missing(vec![
                        project.join("absent.inc"),
                        headers.join("absent.inc")
                    ])
                ),
            ]
        );
        assert_eq!(closure.files.len(), 2, "the two files found are held");
    }

    #[test]
    fn a_kept_source_holds_its_files_and_compiles_from_its_include_folder() {
        let (project, sources, id) = kept_source("held");
        let bundle = sources.get_bundle(id).expect("the source");
        assert_eq!(bundle.file(), Some(Path::new("main.va")));
        let mut names: Vec<_> = bundle
            .files()
            .iter()
            .map(|file| {
                file.logical_path()
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names, ["params.inc", "shared.inc", "veriloga-build.toml"]);
        assert!(bundle.unsaved_disk_files().is_empty());
        let _ = std::fs::remove_dir_all(project);
    }

    #[test]
    fn reading_again_takes_an_outside_change_and_keeps_an_unsaved_edit() {
        let (project, mut sources, id) = kept_source("reread");
        let before = sources.clone();
        write(&project.join("params.inc"), "`define GAIN 3\n");
        let read = read_source_files(&mut sources, Some(&project));
        assert!(read.problems.is_empty(), "{:?}", read.problems);
        assert_eq!(read.changed, [id]);
        let params = |sources: &ProjectSourceRegistry| {
            sources
                .get_bundle(id)
                .and_then(|bundle| {
                    bundle
                        .files()
                        .iter()
                        .find(|file| file.logical_path().ends_with("params.inc"))
                })
                .map(|file| file.content().to_owned())
        };
        assert_eq!(params(&sources).as_deref(), Some("`define GAIN 3\n"));
        assert!(
            sources.same_authored_content(&before),
            "a change made outside leaves nothing to save"
        );

        let root = sources
            .get_bundle(id)
            .expect("the source")
            .root()
            .logical_path()
            .to_owned();
        let edited = MAIN.replace("module amp", "// edited\nmodule amp");
        sources
            .replace_bundle_file_content(id, &root, edited.clone())
            .expect("the edit is made");
        assert!(
            !sources.same_authored_content(&before),
            "an edit is unsaved"
        );
        let read = read_source_files(&mut sources, Some(&project));
        assert!(read.changed.is_empty());
        assert_eq!(
            sources.get_bundle(id).expect("the source").root().content(),
            edited,
            "the unsaved edit is kept"
        );
        let _ = std::fs::remove_dir_all(project);
    }

    /// A file and a header with a micro sign from an older Windows editor are
    /// read, and saved in the encoding they have. A character that encoding
    /// lacks is refused by its line until the file is kept as UTF-8.
    #[test]
    fn a_source_in_an_older_encoding_is_read_and_saved_in_it() {
        let (project, mut sources, id) = kept_source("encoding");
        let (main, header) = (project.join("main.va"), project.join("params.inc"));
        std::fs::write(&main, [b"// 5 \xB5A\n", MAIN.as_bytes()].concat()).expect("written");
        std::fs::write(&header, b"`define GAIN 2 // \xB0C\n").expect("written");
        let read = read_source_files(&mut sources, Some(&project));
        assert_eq!(read.problems, Vec::<String>::new());
        let bundle = sources.get_bundle(id).expect("the source");
        let root = bundle.root().logical_path().to_owned();
        assert_eq!(bundle.root().content(), format!("// 5 \u{b5}A\n{MAIN}"));
        assert!(
            bundle
                .files()
                .iter()
                .any(|file| file.content() == "`define GAIN 2 // \u{b0}C\n")
        );

        let edit = |sources: &mut ProjectSourceRegistry, first: &str| {
            sources
                .replace_bundle_file_content(id, &root, format!("{first}\n{MAIN}"))
                .expect("the edit is made");
        };
        edit(&mut sources, "// 6 \u{b5}A");
        assert_eq!(source_files_outside_encoding(&sources), []);
        write_source_files(&mut sources).expect("the save writes");
        let written = std::fs::read(&main).expect("the file");
        assert!(written.starts_with(b"// 6 \xB5A\n"), "{written:?}");

        edit(&mut sources, "// 6 \u{b5}A into 1 k\u{3a9}");
        let unfit = source_files_outside_encoding(&sources);
        assert_eq!(unfit.len(), 1);
        assert_eq!((unfit[0].1.line, unfit[0].1.character), (1, '\u{3a9}'));
        let refused = write_source_files(&mut sources).expect_err("the save is refused");
        assert!(
            refused.contains(
                "Line 1 has the character \u{201c}\u{3a9}\u{201d}, which Windows-1252 cannot hold."
            ),
            "{refused}"
        );
        assert_eq!(std::fs::read(&main).expect("the file"), written);
        keep_source_file_as_utf8(&unfit[0].0).expect("the file is kept as UTF-8");
        write_source_files(&mut sources).expect("the save writes");
        assert!(
            std::fs::read_to_string(&main)
                .expect("the file is UTF-8")
                .starts_with("// 6 \u{b5}A into 1 k\u{3a9}\n")
        );
        let _ = std::fs::remove_dir_all(project);
    }

    /// The first file of an include's name is the one it means: when it
    /// cannot be read that is said, and no other of its name takes its place.
    #[test]
    fn an_include_that_cannot_be_read_is_named_and_not_passed_over() {
        let (project, mut sources, id) = kept_source("unreadable");
        // UTF-16 cut in the middle of a character.
        std::fs::write(project.join("shared.inc"), b"\xFF\xFE/\0/").expect("written");
        let read = read_source_files(&mut sources, Some(&project));
        assert_eq!(
            read.problems,
            [format!(
                "{} could not be read: UTF-16 data has odd number of bytes",
                project.join("shared.inc").display()
            )]
        );
        let bundle = sources.get_bundle(id).expect("the source");
        assert!(
            !bundle
                .files()
                .iter()
                .any(|file| file.logical_path().ends_with("shared.inc"))
        );
        let _ = std::fs::remove_dir_all(project);
    }

    #[test]
    fn a_save_writes_each_edited_file_and_never_over_a_change_made_on_disk() {
        let (project, mut sources, id) = kept_source("save");
        let root = sources
            .get_bundle(id)
            .expect("the source")
            .root()
            .logical_path()
            .to_owned();
        let edited = MAIN.replace("module amp", "// edited\nmodule amp");
        sources
            .replace_bundle_file_content(id, &root, edited.clone())
            .expect("the edit is made");

        write(&project.join("main.va"), "// changed outside\n");
        let refused = write_source_files(&mut sources).expect_err("the save is refused");
        assert!(refused.contains("changed on disk"), "{refused}");
        assert_eq!(
            std::fs::read_to_string(project.join("main.va")).expect("the file"),
            "// changed outside\n"
        );

        write(&project.join("main.va"), MAIN);
        let written = write_source_files(&mut sources).expect("the save writes");
        assert_eq!(written.len(), 1);
        assert_eq!(
            std::fs::read_to_string(project.join("main.va")).expect("the file"),
            edited
        );
        assert!(
            sources
                .get_bundle(id)
                .expect("the source")
                .unsaved_disk_files()
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(project);
    }

    /// What a project file, an autosave or a checkpoint keeps of `sources`,
    /// read again in a later session.
    fn kept(sources: &ProjectSourceRegistry) -> ProjectSourceRegistry {
        serde_json::from_str(&serde_json::to_string(sources).expect("the sources are kept"))
            .expect("the sources are read again")
    }

    /// An edit a session never saved is still one when a later session reads
    /// it back, and a file with none takes what the disk holds.
    #[test]
    fn an_edit_brought_back_in_a_later_session_is_kept_and_saved() {
        let (project, mut sources, id) = kept_source("recovered");
        let root = sources
            .get_bundle(id)
            .expect("the source")
            .root()
            .logical_path()
            .to_owned();
        let edited = MAIN.replace("module amp", "// edited\nmodule amp");
        sources
            .replace_bundle_file_content(id, &root, edited.clone())
            .expect("the edit is made");
        let mut later = kept(&sources);
        write(&project.join("params.inc"), "`define GAIN 3\n");
        let read = read_source_files(&mut later, Some(&project));
        assert!(read.problems.is_empty(), "{:?}", read.problems);
        let bundle = later.get_bundle(id).expect("the source");
        assert_eq!(bundle.root().content(), edited, "the edit is kept");
        assert!(
            bundle
                .files()
                .iter()
                .any(|file| file.content() == "`define GAIN 3\n"),
            "a file with no edit is read"
        );
        write_source_files(&mut later).expect("the save writes the edit");
        assert_eq!(
            std::fs::read_to_string(project.join("main.va")).expect("the file"),
            edited
        );
        let _ = std::fs::remove_dir_all(project);
    }

    /// A text whose file was never read here is compared with the disk, and
    /// kept, never written over it, when they differ.
    #[test]
    fn a_text_never_compared_with_its_file_is_kept_and_not_written_over_it() {
        let (project, mut sources, id) = kept_source("older");
        // An older version of the project, brought back as one of its own.
        let mut older = kept(&sources);
        let root = sources
            .get_bundle(id)
            .expect("the source")
            .root()
            .logical_path()
            .to_owned();
        sources
            .replace_bundle_file_content(id, &root, "// newer\n".to_owned())
            .expect("the edit is made");
        write_source_files(&mut sources).expect("the newer text is saved");
        older.hold_texts_over_disk();
        let mut older = kept(&older);
        read_source_files(&mut older, Some(&project));
        let bundle = older.get_bundle(id).expect("the source");
        assert_eq!(bundle.root().content(), MAIN, "the older text is kept");
        assert_eq!(
            bundle.disk_text(&root).changed,
            Some(source_text_digest("// newer\n"))
        );
        assert_eq!(
            bundle.unsaved_disk_files().len(),
            1,
            "a file that holds the same text has nothing to save"
        );
        write_source_files(&mut older).expect_err("the save asks first");
        assert_eq!(
            std::fs::read_to_string(project.join("main.va")).expect("the file"),
            "// newer\n"
        );
        let _ = std::fs::remove_dir_all(project);
    }

    /// A change made outside under an unsaved edit is written over only once
    /// the reader keeps their own text, and only for the version they were
    /// told of.
    #[test]
    fn a_text_kept_over_a_change_is_written_over_that_change_alone() {
        let (project, mut sources, id) = kept_source("kept-over");
        let root = sources
            .get_bundle(id)
            .expect("the source")
            .root()
            .logical_path()
            .to_owned();
        let file = project.join("main.va");
        let on_disk = || std::fs::read_to_string(&file).expect("the file");
        let mine = MAIN.replace("module amp", "// mine\nmodule amp");
        sources
            .replace_bundle_file_content(id, &root, mine.clone())
            .expect("the edit is made");
        assert!(source_files_changed_on_disk(&mut sources).is_empty());

        write(&file, "// outside\n");
        let changed = source_files_changed_on_disk(&mut sources);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].path, file);
        assert!(
            sources
                .get_bundle(id)
                .is_some_and(|bundle| bundle.changed_under_edit(&root))
        );
        sources.keep_text_over_disk(&root);
        write(&file, "// outside again\n");
        write_source_files(&mut sources).expect_err("a later change asks again");
        assert_eq!(on_disk(), "// outside again\n");

        assert_eq!(source_files_changed_on_disk(&mut sources).len(), 1);
        sources.keep_text_over_disk(&root);
        assert!(source_files_changed_on_disk(&mut sources).is_empty());
        write_source_files(&mut sources).expect("the save writes the text kept");
        assert_eq!(on_disk(), mine);
        let _ = std::fs::remove_dir_all(project);
    }

    /// The text on disk replaces an unsaved edit in every cell that includes
    /// the file, and a file that cannot be read leaves the edit alone.
    #[test]
    fn a_file_read_over_its_edit_is_read_in_every_cell() {
        let project = folder("read-over");
        let shared = project.join("common.vams");
        write(&shared, "// common\n");
        let mut sources = ProjectSourceRegistry::default();
        let first = including_source(&project, "one");
        let second = including_source(&project, "two");
        let header = named(&first, "common.vams");
        let ids = [first.id(), second.id()];
        sources.insert_bundle(first).expect("held");
        sources.insert_bundle(second).expect("held");
        sources
            .replace_bundle_file_content(ids[0], &header, "// mine\n".to_owned())
            .expect("the edit is made");
        let texts = |sources: &ProjectSourceRegistry| {
            ids.map(|id| {
                sources
                    .get_bundle(id)
                    .and_then(|bundle| bundle.file_content(&header))
                    .expect("the header")
                    .to_owned()
            })
        };

        std::fs::remove_file(&shared).expect("the file goes");
        reload_source_file(&mut sources, ids[1], &header, Some(&project))
            .expect_err("there is nothing to read");
        assert_eq!(texts(&sources), ["// mine\n", "// mine\n"]);
        assert_eq!(
            sources
                .get_bundle(ids[0])
                .expect("the source")
                .unsaved_disk_files()
                .len(),
            1
        );

        write(&shared, "// outside\n");
        let changed = reload_source_file(&mut sources, ids[1], &header, Some(&project))
            .expect("the file is read");
        assert_eq!(changed.len(), 2);
        assert_eq!(texts(&sources), ["// outside\n", "// outside\n"]);
        assert!(source_files_changed_on_disk(&mut sources).is_empty());
        assert!(
            write_source_files(&mut sources)
                .expect("the save has nothing to write")
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(project);
    }

    /// An include with an unsaved edit stays held when the main file stops
    /// including it, is saved as any other, and only then goes.
    #[test]
    fn an_edited_include_no_longer_included_is_kept_until_it_is_saved() {
        let (project, mut sources, id) = kept_source("left-out");
        let bundle = sources.get_bundle(id).expect("the source");
        let (root, include) = (
            bundle.root().logical_path().to_owned(),
            named(bundle, "params.inc"),
        );
        let edited = "`define GAIN 7\n";
        sources
            .replace_bundle_file_content(id, &include, edited.to_owned())
            .expect("the edit is made");
        sources
            .replace_bundle_file_content(
                id,
                &root,
                MAIN.replace("`include \"params.inc\"", "// `include \"params.inc\""),
            )
            .expect("the include is taken out");
        for _ in 0..2 {
            let read = read_source_files(&mut sources, Some(&project));
            assert!(read.problems.is_empty(), "{:?}", read.problems);
        }
        let bundle = sources.get_bundle(id).expect("the source");
        assert_eq!(bundle.file_content(&include), Some(edited));
        assert!(
            bundle
                .dependencies()
                .iter()
                .all(|edge| edge.imported() != include),
            "nothing includes it"
        );
        write_source_files(&mut sources).expect("the save writes both");
        assert_eq!(
            std::fs::read_to_string(project.join("params.inc")).expect("the file"),
            edited
        );
        read_source_files(&mut sources, Some(&project));
        assert!(
            !sources
                .get_bundle(id)
                .expect("the source")
                .contains_file(&include),
            "a saved file nothing includes is held no longer"
        );
        let _ = std::fs::remove_dir_all(project);
    }

    /// The source of the cell `cell`, kept in `<cell>.va` of `project` and
    /// including `common.vams` there.
    fn including_source(project: &Path, cell: &str) -> ProjectSourceBundle {
        let file = project.join(format!("{cell}.va"));
        write(
            &file,
            &format!("`include \"common.vams\"\nmodule {cell}; endmodule\n"),
        );
        let mut bundle = ProjectSourceBundle::try_new(
            ProjectSourceOwner::cell_view(crate::state::CellViewRef::new("lib", cell, "veriloga")),
            format!("{cell}.va"),
            std::fs::read_to_string(&file).expect("the file"),
            [],
            [],
        )
        .expect("the source is made");
        keep_bundle_in_file(&mut bundle, Some(&file), Some(project))
            .expect("the source is kept in its file");
        bundle
    }

    /// The logical path of the file `name` of `bundle`.
    fn named(bundle: &ProjectSourceBundle, name: &str) -> String {
        bundle
            .files()
            .iter()
            .map(|file| file.logical_path())
            .find(|path| path.ends_with(name))
            .expect("the file is held")
            .to_owned()
    }

    /// A header two cells include is one text: an edit made through either
    /// is in both, a cell added later has it too, a save writes the file
    /// once, and a change made outside reaches both.
    #[test]
    fn a_header_two_cells_include_is_one_text() {
        let project = folder("shared-header");
        write(&project.join("common.vams"), "// common\n");
        let mut sources = ProjectSourceRegistry::default();
        let first = including_source(&project, "one");
        let second = including_source(&project, "two");
        let header = named(&first, "common.vams");
        let (one, two) = (first.id(), second.id());
        sources.insert_bundle(first).expect("held");
        sources.insert_bundle(second).expect("held");
        let text = |sources: &ProjectSourceRegistry, id| {
            sources
                .get_bundle(id)
                .and_then(|bundle| bundle.file_content(&header))
                .expect("the header")
                .to_owned()
        };
        sources
            .replace_bundle_file_content(one, &header, "// common\n// one\n".to_owned())
            .expect("the edit is made");
        assert_eq!(text(&sources, two), "// common\n// one\n");
        let both = "// common\n// one\n// two\n";
        sources
            .replace_bundle_files_transactionally(two, [(header.clone(), both.to_owned())])
            .expect("the edit is made");
        assert_eq!(text(&sources, one), both);
        let late = including_source(&project, "late");
        let third = late.id();
        assert_eq!(late.file_content(&header), Some("// common\n"));
        sources.insert_bundle(late).expect("held");
        assert_eq!(text(&sources, third), both);

        read_source_files(&mut sources, Some(&project));
        let written = write_source_files(&mut sources).expect("the save writes the header");
        assert_eq!(written.len(), 3, "each cell knows what was written");
        assert_eq!(
            std::fs::read_to_string(project.join("common.vams")).expect("the file"),
            both
        );
        assert!(
            sources
                .iter_bundles()
                .all(|bundle| bundle.unsaved_disk_files().is_empty())
        );
        write(&project.join("common.vams"), "// outside\n");
        let read = read_source_files(&mut sources, Some(&project));
        assert_eq!(read.changed.len(), 3, "each cell's text changed");
        for id in [one, two, third] {
            assert_eq!(text(&sources, id), "// outside\n");
        }
        let _ = std::fs::remove_dir_all(project);
    }

    #[test]
    fn a_new_source_is_written_to_a_free_name_in_the_project_folder() {
        let project = folder("new");
        write(&project.join("amp.va"), "// taken\n");
        let mut bundle = ProjectSourceBundle::try_new(
            ProjectSourceOwner::cell_view(crate::state::CellViewRef::new("lib", "amp", "veriloga")),
            "amp.va",
            "module amp; endmodule\n",
            [],
            [],
        )
        .expect("the source is made");
        keep_bundle_in_file(&mut bundle, None, Some(&project)).expect("the file is written");
        assert_eq!(bundle.file(), Some(Path::new("amp_1.va")));
        assert_eq!(
            std::fs::read_to_string(project.join("amp_1.va")).expect("the file"),
            "module amp; endmodule\n"
        );
        let _ = std::fs::remove_dir_all(project);
    }
}
