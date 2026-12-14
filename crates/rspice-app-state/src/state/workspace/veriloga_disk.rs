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
//! saved. Reading again takes the disk's text for every file without an
//! unsaved edit, and keeps the edit where there is one. A save writes each
//! file whose text is not the disk's, and refuses one that changed on disk
//! since it was read rather than write over that change.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::state::project_sources::{
    ProjectSourceBundle, ProjectSourceDiskFile, ProjectSourceRegistry, disk_logical_path,
    source_text_digest,
};

/// How one include of a source kept in files resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskInclude {
    /// A file of the source, by its logical path.
    Found(String),
    /// A standard header the compiler supplies.
    BuiltIn,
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
    /// Where each file is on disk and what was read there.
    pub disk: BTreeMap<String, ProjectSourceDiskFile>,
    /// Every include, in the order the preprocessor reaches it.
    pub includes: Vec<DiskIncludeLine>,
}

/// Read the source whose main file is `root`, its includes looked for in
/// `include_folders` after beside the including file, and its conditionals
/// read under `defines` less `undefines`. A file `held` answers for keeps
/// that text and what was last read of it, an edit not yet saved; every
/// other file is read from disk.
///
/// Refused, in the reader's words, when the main file cannot be read.
pub fn read_disk_closure(
    root: &Path,
    include_folders: &[PathBuf],
    defines: &[(String, String)],
    undefines: &[String],
    held: &dyn Fn(&str) -> Option<(String, ProjectSourceDiskFile)>,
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
    held: &'a dyn Fn(&str) -> Option<(String, ProjectSourceDiskFile)>,
    /// By folded logical path: the logical path, the text, and where it is.
    read: std::cell::RefCell<BTreeMap<String, (String, String, ProjectSourceDiskFile)>>,
    includes: std::cell::RefCell<Vec<DiskIncludeLine>>,
}

impl DiskFiles<'_> {
    /// The text of the file at `path`: what `held` keeps of it, with what
    /// was last read of it, else what disk holds now, with its digest. A
    /// held edit keeps the digest it was made over, so a save still tells a
    /// change made on disk since.
    fn text(&self, path: &Path) -> Result<String, String> {
        let logical = disk_logical_path(&path.to_string_lossy())
            .ok_or_else(|| format!("{} is not a whole path.", path.display()))?;
        if let Some((_, text, _)) = self.read.borrow().get(&logical.to_lowercase()) {
            return Ok(text.clone());
        }
        let (text, disk) = match (self.held)(&logical) {
            Some(held) => held,
            None => {
                let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
                let text =
                    String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text.".to_owned())?;
                let digest = source_text_digest(&text);
                (
                    text,
                    ProjectSourceDiskFile {
                        path: path.to_path_buf(),
                        digest: Some(digest),
                    },
                )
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
            if let Ok(text) = self.text(place)
                && let Some(logical) = disk_logical_path(&place.to_string_lossy())
            {
                self.includes.borrow_mut().push(DiskIncludeLine {
                    including,
                    requested: requested.to_owned(),
                    include: DiskInclude::Found(logical),
                });
                return Ok(Some(self.document(place, text)));
            }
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
        // A missing file stands in as an empty one, so the walk goes on and
        // every missing file is listed, not only the first.
        let stand_in = format!("\0missing/{}", self.includes.borrow().len());
        self.includes.borrow_mut().push(DiskIncludeLine {
            including,
            requested: requested.to_owned(),
            include: DiskInclude::Missing(places),
        });
        Ok(Some(rspice_veriloga::SourceDocument::provided(
            stand_in,
            String::new(),
        )))
    }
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
                .map(|path| folder.join(path))
                .collect()
        })
        .unwrap_or_default()
}

fn profile_of(
    bundle: &ProjectSourceBundle,
) -> Option<rspice_simulation::project_veriloga::build_profile::VerilogABuildProfile> {
    rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile(bundle)
        .ok()
        .map(|resolved| resolved.profile)
}

/// Read again from disk each source of `sources` kept in files, the
/// project's folder being `project_folder`. `keep_edits` keeps the text of
/// each file with an edit not yet saved; without it, as when a project
/// opens, the disk's text is taken for every file.
///
pub fn read_source_files(
    sources: &mut ProjectSourceRegistry,
    project_folder: Option<&Path>,
    keep_edits: bool,
) -> SourceFilesRead {
    let ids: Vec<_> = sources
        .iter_bundles()
        .filter(|bundle| bundle.file().is_some())
        .map(ProjectSourceBundle::id)
        .collect();
    let mut read = SourceFilesRead::default();
    for id in ids {
        match read_source_file(sources, id, project_folder, keep_edits) {
            Ok(true) => read.changed.push(id),
            Ok(false) => {}
            Err(problem) => read.problems.push(problem),
        }
    }
    read
}

/// What reading the sources kept in files again found.
#[derive(Debug, Default)]
pub struct SourceFilesRead {
    /// The sources whose text or files changed.
    pub changed: Vec<crate::state::ProjectSourceId>,
    /// What could not be read, a sentence per source.
    pub problems: Vec<String>,
}

/// [`read_source_files`] for the one source `id`. Returns whether it
/// changed.
pub fn read_source_file(
    sources: &mut ProjectSourceRegistry,
    id: crate::state::ProjectSourceId,
    project_folder: Option<&Path>,
    keep_edits: bool,
) -> Result<bool, String> {
    let Some(bundle) = sources.get_bundle(id) else {
        return Ok(false);
    };
    let Some(root) = bundle.file_path(project_folder) else {
        return Ok(false);
    };
    let folders = disk_include_folders(bundle, &root);
    let profile = profile_of(bundle);
    let defines: Vec<(String, String)> = profile
        .iter()
        .flat_map(|profile| &profile.preprocessor.defines)
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let undefines: Vec<String> = profile
        .map(|profile| profile.preprocessor.undefines)
        .unwrap_or_default();
    let edits: BTreeMap<String, (String, ProjectSourceDiskFile)> = if keep_edits {
        bundle
            .unsaved_disk_files()
            .into_iter()
            .filter_map(|(logical, text)| {
                bundle
                    .disk_file(logical)
                    .map(|disk| (logical.to_lowercase(), (text.to_owned(), disk.clone())))
            })
            .collect()
    } else {
        BTreeMap::new()
    };
    let held = |logical: &str| edits.get(&logical.to_lowercase()).cloned();
    let closure = read_disk_closure(&root, &folders, &defines, &undefines, &held)?;
    sources
        .replace_bundle_from_disk(id, closure.root, closure.files, closure.edges, closure.disk)
        .map_err(|error| error.to_string())
}

/// Write each file of `sources` kept in files whose text is not the disk's.
/// A file changed on disk since it was read is not written over: the save
/// is refused, naming it, and nothing of that source is written.
///
/// Returns the files written, by source and logical path, with the digest
/// each now has on disk.
pub fn write_source_files(
    sources: &mut ProjectSourceRegistry,
) -> Result<Vec<(crate::state::ProjectSourceId, String, ProjectSourceDiskFile)>, String> {
    let mut written = Vec::new();
    let mut refusals = Vec::new();
    let unsaved: Vec<_> = sources
        .iter_bundles()
        .filter(|bundle| bundle.file().is_some())
        .flat_map(|bundle| {
            bundle
                .unsaved_disk_files()
                .into_iter()
                .filter_map(|(logical, text)| {
                    bundle.disk_file(logical).map(|disk| {
                        (
                            bundle.id(),
                            logical.to_owned(),
                            text.to_owned(),
                            disk.clone(),
                        )
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect();
    // Every file is looked at before any is written, so a refusal leaves
    // the disk as it was. A file that already holds the text to write is no
    // conflict: a save that stopped part way wrote it.
    for (_, _, text, disk) in &unsaved {
        let on_disk = std::fs::read(&disk.path)
            .ok()
            .map(|bytes| source_text_digest(&String::from_utf8_lossy(&bytes)));
        if on_disk != disk.digest && on_disk != Some(source_text_digest(text)) {
            refusals.push(format!(
                "{} changed on disk since it was read. Nothing was saved over it.",
                disk.path.display()
            ));
        }
    }
    if !refusals.is_empty() {
        return Err(refusals.join(" "));
    }
    for (id, logical, text, disk) in &unsaved {
        if let Err(error) = write_through_temporary(&disk.path, text) {
            refusals.push(format!(
                "{} could not be written: {error}",
                disk.path.display()
            ));
            continue;
        }
        written.push((
            *id,
            logical.clone(),
            ProjectSourceDiskFile {
                path: disk.path.clone(),
                digest: Some(source_text_digest(text)),
            },
        ));
    }
    for (id, logical, disk) in &written {
        sources.record_disk_file(*id, logical, disk.clone());
    }
    if refusals.is_empty() {
        Ok(written)
    } else {
        Err(refusals.join(" "))
    }
}

/// Write `text` to `path` through a file beside it, renamed over it once
/// whole, so a failed write never leaves half a file.
fn write_through_temporary(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".rspice-saving");
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

/// Keep `bundle` in files from now on: in the file at `path` when one is
/// given, the file an import read it from; else in a new file in
/// `project_folder` named as its main file is, its text written there now.
/// The files its includes reach are then read from disk. A project with no
/// folder keeps the source as text in the project.
pub fn keep_bundle_in_file(
    bundle: &mut ProjectSourceBundle,
    path: Option<&Path>,
    project_folder: Option<&Path>,
) -> Result<(), String> {
    let path = match path {
        Some(path) => path.to_path_buf(),
        None => {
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
            write_through_temporary(&path, root.content())
                .map_err(|error| format!("{} could not be written: {error}", path.display()))?;
            path
        }
    };
    let id = bundle.id();
    let mut single = ProjectSourceRegistry::default();
    single
        .insert_bundle(bundle.clone())
        .map_err(|error| error.to_string())?;
    single.set_bundle_file(id, Some(&path), project_folder);
    read_source_file(&mut single, id, project_folder, false)?;
    *bundle = single
        .remove_bundle(id)
        .ok_or_else(|| "The source went while it was read.".to_owned())?;
    Ok(())
}

/// Write a new file at `path` holding `text`, never over a file already
/// there, and return what a source records of it.
pub fn write_new_source_file(path: &Path, text: &str) -> Result<ProjectSourceDiskFile, String> {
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
    Ok(ProjectSourceDiskFile {
        path: path.to_path_buf(),
        digest: Some(source_text_digest(text)),
    })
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
        let read = read_source_files(&mut sources, Some(&project), true);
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
        let read = read_source_files(&mut sources, Some(&project), true);
        assert!(read.changed.is_empty());
        assert_eq!(
            sources.get_bundle(id).expect("the source").root().content(),
            edited,
            "the unsaved edit is kept"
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
