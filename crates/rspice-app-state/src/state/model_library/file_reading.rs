//! Reading model files off the interface thread.
//!
//! Add model file… and Simulate's Add file… read files through this one
//! reader: each file on a worker thread, with the number read so far for a
//! progress line and a Cancel the worker checks between files and inside
//! each read. The library folders are read by a worker of their own, file by
//! file through [`read_model_file`]. A file is read by the engine's include
//! reader, so what it lists is what a run reads.
//!
//! A file is read where it is on this computer, or from its bytes where no
//! path is known: a browser's picker, and a drop on its page, hand over the
//! files themselves. Those are read by the browser's worker, and the project
//! always keeps a copy of them.

#[cfg(target_arch = "wasm32")]
mod browser;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rspice_model_library::file_contents::is_veriloga;
pub use rspice_model_library::file_contents::{ModelFileContents, SkippedDefinition};
use rspice_simulation::model_import::{FileNaming, HandedFiles, read_handed_model_file};

use super::{ModelLibrary, ModelLibraryManager};
use crate::state::MAX_PROJECT_CODE_SOURCE_BYTES;
use crate::state::workspace::{ImportClosure, resolve_veriloga_import};

/// One file read: what it holds and the library it becomes, or why it was
/// not read.
#[derive(Debug, Clone)]
pub struct ModelFileRead {
    pub path: PathBuf,
    pub outcome: Result<ReadModelFile, String>,
}

/// A file read whole.
#[derive(Debug, Clone)]
pub struct ReadModelFile {
    pub contents: ModelFileContents,
    /// The library the catalogue holds for it: its models, sections and the
    /// bytes of every file it reads. A Verilog-A file is no library.
    pub library: Option<ModelLibrary>,
    /// A Verilog-A file's includes, each found beside it, supplied by the
    /// compiler or missing, and the top modules it declares: what its cells
    /// are made from.
    pub veriloga: Option<ImportClosure>,
    /// The text of a Verilog-A file handed over as bytes, and of each file
    /// it includes, by name: no path reads them again when the cells are
    /// made. Empty for a file on this computer.
    pub handed_sources: Vec<(String, String)>,
    /// How the file was handed over as bytes, which says how to hand over a
    /// file it includes that was not; none for a file on this computer.
    pub handed: Option<FileNaming>,
}

/// Model files handed over as bytes rather than by path.
#[derive(Clone)]
pub struct HandedModelFiles {
    naming: FileNaming,
    files: Vec<(String, Vec<u8>)>,
    /// The files to read. Without it, each file no other one includes.
    entries: Option<Vec<String>>,
}

impl std::fmt::Debug for HandedModelFiles {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HandedModelFiles")
            .field("naming", &self.naming)
            .field("files", &self.files.len())
            .field("entries", &self.entries)
            .finish()
    }
}

impl HandedModelFiles {
    /// Files picked, each by its name alone.
    #[must_use]
    pub const fn picked(files: Vec<(String, Vec<u8>)>) -> Self {
        Self {
            naming: FileNaming::Picked,
            files,
            entries: None,
        }
    }

    /// Files dropped, each by its name alone.
    #[must_use]
    pub const fn dropped(files: Vec<(String, Vec<u8>)>) -> Self {
        Self {
            naming: FileNaming::Dropped,
            files,
            entries: None,
        }
    }

    /// The files of a folder, each by its path in it.
    #[must_use]
    pub const fn folder(files: Vec<(String, Vec<u8>)>) -> Self {
        Self {
            naming: FileNaming::Folder,
            files,
            entries: None,
        }
    }

    /// Whether these are a folder's files, by their paths in it.
    #[must_use]
    pub fn is_folder(&self) -> bool {
        self.naming == FileNaming::Folder
    }

    /// The files written under a model file's extension, those nearest the
    /// folder first: what there is to choose among.
    #[must_use]
    pub fn model_files(&self) -> Vec<String> {
        let mut names = self
            .files
            .iter()
            .map(|(name, _)| name.clone())
            .filter(|name| is_model_file(Path::new(name)))
            .collect::<Vec<_>>();
        names.sort_by_key(|name| (name.matches('/').count(), name.to_lowercase()));
        names
    }

    /// Every file's name, in the order the files were handed over.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.files.iter().map(|(name, _)| name.clone()).collect()
    }

    /// Read these files of the folder, with the files they include.
    #[must_use]
    pub fn reading(mut self, entries: Vec<String>) -> Self {
        self.entries = Some(entries);
        self
    }

    /// These files with `more` picked or dropped after them: one of a name
    /// held already takes its place.
    #[must_use]
    pub fn with(mut self, more: Self) -> Self {
        for (name, bytes) in more.files {
            let held = self
                .files
                .iter_mut()
                .find(|(held, _)| held.eq_ignore_ascii_case(&name));
            match held {
                Some(held) => *held = (name, bytes),
                None => self.files.push((name, bytes)),
            }
        }
        self
    }
}

/// Read `path` against `catalog`, which it does not change: what it holds,
/// and the library it becomes.
pub fn read_model_file(
    catalog: &ModelLibraryManager,
    path: &Path,
    cancel: &Arc<AtomicBool>,
) -> Result<ReadModelFile, String> {
    if is_veriloga(path) {
        return read_veriloga_file(path);
    }
    let mut candidate = catalog.clone();
    let (name, contents) = candidate.read_library_file(path, cancel)?;
    let library = candidate
        .get_library(&name)
        .cloned()
        .ok_or_else(|| format!("its library {name} did not load"))?;
    Ok(ReadModelFile {
        contents,
        library: Some(library),
        veriloga: None,
        handed_sources: Vec::new(),
        handed: None,
    })
}

/// [`read_model_file`] on a worker, where a reader that stops unexpectedly
/// is one file not read and not the end of the rest.
pub(crate) fn read_model_file_whatever_it_holds(
    catalog: &ModelLibraryManager,
    path: &Path,
    cancel: &Arc<AtomicBool>,
) -> Result<ReadModelFile, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        read_model_file(catalog, path, cancel)
    }))
    .unwrap_or_else(|_| Err("the reader stopped unexpectedly".to_owned()))
}

/// Read `entry`, one of the files handed over, against `catalog`: what it
/// holds, and the library that keeps a copy of it and of the files it
/// includes.
fn read_handed_file(
    catalog: &ModelLibraryManager,
    handed: &HandedFiles,
    entry: &str,
) -> Result<ReadModelFile, String> {
    if is_veriloga(Path::new(entry)) {
        return read_handed_veriloga(handed, entry);
    }
    let read = read_handed_model_file(handed, entry)?;
    Ok(handed_library(catalog, handed, read))
}

/// What `read`, one of the files `handed` over, becomes in `catalog`, under a
/// name none of its files has.
fn handed_library(
    catalog: &ModelLibraryManager,
    handed: &HandedFiles,
    read: rspice_simulation::model_import::ReadModelFile,
) -> ReadModelFile {
    let mut library = read.library;
    if let Some(root) = &library.root_path {
        library.name = catalog.catalog().free_name(root);
    }
    ReadModelFile {
        contents: read.contents,
        library: Some(library),
        veriloga: None,
        handed_sources: Vec::new(),
        handed: Some(handed.naming()),
    }
}

/// A Verilog-A file handed over, read as one on this computer is, with its
/// includes found among the files handed over with it.
fn read_handed_veriloga(handed: &HandedFiles, entry: &str) -> Result<ReadModelFile, String> {
    let text = |name: &str| handed.bytes(name).map(<[u8]>::to_vec);
    let bytes = text(entry).ok_or_else(|| "it was not handed over".to_owned())?;
    let (mut read, sources) = read_veriloga(Path::new(entry), &bytes, &|logical| {
        let name = handed.included(entry, logical).ok().flatten()?;
        text(name)
            .filter(|bytes| bytes.len() <= MAX_PROJECT_CODE_SOURCE_BYTES)
            .and_then(|bytes| String::from_utf8(bytes).ok())
    })?;
    read.handed_sources = sources.into_iter().collect();
    read.handed = Some(handed.naming());
    Ok(read)
}

/// A Verilog-A file read the way File > Import reads it: its includes, from
/// the files beside it, and the top modules the whole declares. A file whose
/// includes are all there and that still does not parse is not read; one
/// missing an include is, so the sheet can say which.
fn read_veriloga_file(path: &Path) -> Result<ReadModelFile, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("it could not be read: {error}"))?;
    let folder = path.parent().map(Path::to_path_buf);
    read_veriloga(path, &bytes, &|logical| {
        read_beside(folder.as_deref(), logical)
    })
    .map(|(read, _)| read)
}

/// The Verilog-A file named `path`, its text and that of each include found
/// with it, by name.
type VerilogARead = (ReadModelFile, BTreeMap<String, String>);

/// Read the Verilog-A file `path` from `bytes`, asking `beside` for the text
/// of each file it includes.
fn read_veriloga(
    path: &Path,
    bytes: &[u8],
    beside: &dyn Fn(&str) -> Option<String>,
) -> Result<VerilogARead, String> {
    let text = rspice_core::netlist::decode_source_bytes(bytes)
        .map_err(|error| format!("it is not text: {error}"))?;
    let root = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "it has no file name".to_owned())?;
    let mut files = BTreeMap::from([(root.clone(), text)]);
    let closure = resolve_veriloga_import(&root, &mut files, beside);
    let veriloga_modules = match (&closure.modules, closure.missing().next()) {
        (Ok(modules), _) => modules.iter().map(|module| module.name.clone()).collect(),
        (Err(reason), None) => return Err(format!("it cannot be read: {reason}")),
        (Err(_), Some(_)) => Vec::new(),
    };
    let read = ReadModelFile {
        contents: ModelFileContents {
            veriloga_modules,
            ..ModelFileContents::default()
        },
        library: None,
        veriloga: Some(closure),
        handed_sources: Vec::new(),
        handed: None,
    };
    Ok((read, files))
}

/// The text of `logical` in `folder`, when it is a file of UTF-8 within the
/// size a project keeps a source at.
fn read_beside(folder: Option<&Path>, logical: &str) -> Option<String> {
    let path = folder?.join(logical);
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_PROJECT_CODE_SOURCE_BYTES as u64 {
        return None;
    }
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

/// Model files being read on a worker thread, between the press that starts
/// them and the frame that takes what they became.
#[derive(Clone)]
pub struct ModelFileReading {
    total: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    outcome: Arc<Mutex<Option<Vec<ModelFileRead>>>>,
}

impl std::fmt::Debug for ModelFileReading {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelFileReading")
            .field("total", &self.total.load(Ordering::Relaxed))
            .field("done", &self.done.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl ModelFileReading {
    /// Read `paths` against a copy of `catalog`, each file into a copy of its
    /// own so one that fails leaves nothing of itself in another's, and call
    /// `finished` once every file is read or the reading is cancelled.
    pub fn start(
        paths: Vec<PathBuf>,
        catalog: ModelLibraryManager,
        finished: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_listing(
            move || paths,
            move |path, cancel| read_model_file(&catalog, path, cancel),
            finished,
        )
    }

    /// Read the one file `path` as the project keeps it when nobody is asked:
    /// a file on its own is copied into the project, one that reads others or
    /// has sections is read where it is.
    pub fn start_as_kept(
        path: PathBuf,
        catalog: ModelLibraryManager,
        finished: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_listing(
            move || vec![path],
            move |path, cancel| {
                let mut read = read_model_file(&catalog, path, cancel)?;
                if let Some(library) = &read.library
                    && read.contents.copied_by_default()
                {
                    read.library = Some(super::copy_of(library)?);
                }
                Ok(read)
            },
            finished,
        )
    }

    /// Read the model files handed over as bytes, each against `catalog`, and
    /// call `finished` once every one is read: on a thread of its own, and in
    /// a browser in its worker. Why none can be read is the refusal.
    pub fn start_handed(
        handed: HandedModelFiles,
        catalog: ModelLibraryManager,
        finished: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let files = HandedFiles::new(handed.files, handed.naming)?;
        let entries = handed.entries.unwrap_or_else(|| files.entries());
        #[cfg(target_arch = "wasm32")]
        {
            let reading = Self::new(entries.len());
            browser::start(reading.clone(), files, entries, catalog, finished);
            Ok(reading)
        }
        #[cfg(not(target_arch = "wasm32"))]
        Self::start_listing(
            move || entries.into_iter().map(PathBuf::from).collect(),
            move |path, _| read_handed_file(&catalog, &files, &path.to_string_lossy()),
            finished,
        )
    }

    fn new(total: usize) -> Self {
        Self {
            total: Arc::new(AtomicUsize::new(total)),
            done: Arc::new(AtomicUsize::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            outcome: Arc::new(Mutex::new(None)),
        }
    }

    fn start_listing(
        list: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
        read: impl Fn(&Path, &Arc<AtomicBool>) -> Result<ReadModelFile, String> + Send + 'static,
        finished: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let reading = Self::new(0);
        let worker = reading.clone();
        std::thread::Builder::new()
            .name("model-file-reader".to_owned())
            .spawn(move || {
                let cancelled = || worker.cancel.load(Ordering::Relaxed);
                let paths = list();
                worker.total.store(paths.len(), Ordering::Relaxed);
                let mut reads = Vec::with_capacity(paths.len());
                for path in paths {
                    if cancelled() {
                        break;
                    }
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        read(&path, &worker.cancel)
                    }))
                    .unwrap_or_else(|_| Err("the reader stopped unexpectedly".to_owned()));
                    reads.push(ModelFileRead { path, outcome });
                    worker.done.fetch_add(1, Ordering::Relaxed);
                }
                if let Ok(mut slot) = worker.outcome.lock() {
                    *slot = Some(if cancelled() { Vec::new() } else { reads });
                }
                finished();
            })
            .map_err(|error| format!("the model file reader could not start: {error}"))?;
        Ok(reading)
    }

    /// How many files are read, of how many.
    #[must_use]
    pub fn progress(&self) -> (usize, usize) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }

    /// Stop reading: the files read so far are dropped, and the reading
    /// finishes with nothing.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        #[cfg(target_arch = "wasm32")]
        browser::stop(&self.cancel);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// What the files became, once the worker is done; `None` before. Taken
    /// once.
    pub fn take(&self) -> Option<Vec<ModelFileRead>> {
        self.outcome.lock().ok().and_then(|mut slot| slot.take())
    }
}

/// Whether `path` is written under a model file's extension, or that of
/// Verilog-A or Touchstone data.
fn is_model_file(path: &Path) -> bool {
    if rspice_touchstone::is_touchstone_name(&path.to_string_lossy()) {
        return true;
    }
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            let extension = extension.to_ascii_lowercase();
            rspice_core::netlist::MODEL_SOURCE_EXTENSIONS.contains(&extension.as_str())
                || matches!(extension.as_str(), "va" | "vams")
        })
}

/// The model files directly in `folder`, in name order: the files written
/// under a model file's extension or Verilog-A's. Or why the folder cannot
/// be read.
pub(crate) fn model_files_in(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = std::fs::read_dir(folder).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "The folder is not there.".to_owned(),
        _ => format!("The folder cannot be read: {error}."),
    })?;
    let mut files = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_model_file(path))
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_library_folder_lists_its_model_files_and_passes_over_the_rest() {
        let folder = std::env::temp_dir().join(format!(
            "rspice-library-folder-{}-{}",
            std::process::id(),
            crate::time_compat::unix_epoch().as_nanos()
        ));
        std::fs::create_dir_all(folder.join("nested")).unwrap();
        for name in [
            "b.lib",
            "a.MOD",
            "c.va",
            "standard.dio",
            "45nm_HP.pm",
            "notes.pdf",
            "nested/d.lib",
        ] {
            std::fs::write(folder.join(name), ".model d1 D\n").unwrap();
        }
        let files = model_files_in(&folder).unwrap();
        let missing = model_files_in(&folder.join("missing"));
        let names = files
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        std::fs::remove_dir_all(&folder).ok();
        assert_eq!(
            names,
            ["45nm_HP.pm", "a.MOD", "b.lib", "c.va", "standard.dio"]
        );
        assert_eq!(missing, Err("The folder is not there.".to_owned()));
    }

    fn finished(reading: &ModelFileReading) -> Vec<ModelFileRead> {
        for _ in 0..1200 {
            if let Some(read) = reading.take() {
                return read;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the reading never finished");
    }

    /// The GF180MCU top file is read on the reader's thread, with its
    /// sections listed, and becomes a library; the count says it is read.
    #[test]
    fn the_gf180_top_file_is_read_with_its_sections() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/gf180mcu/models/sm141064.ngspice");
        let reading =
            ModelFileReading::start(vec![root], ModelLibraryManager::new(), || {}).unwrap();
        let read = finished(&reading);
        assert_eq!(reading.progress(), (1, 1));
        let file = read[0].outcome.as_ref().expect("the GF180 top file reads");
        for section in ["typical", "ff", "ss", "statistical", "nmos_3p3_t"] {
            assert!(
                file.contents.sections.iter().any(|name| name == section),
                "{section} in {:?}",
                file.contents.sections
            );
        }
        assert!(
            !file.contents.copied_by_default(),
            "a process library is linked"
        );
        let library = file.library.as_ref().expect("it becomes a library");
        // One count, one meaning: the sheet lists each model and subcircuit
        // once across every section, as the Dependencies page counts them,
        // not the section a run reads.
        assert_eq!(file.contents.models.len(), library.defined_model_count());
        assert_eq!(
            file.contents.subcircuits.len(),
            library.defined_subcircuit_count()
        );
    }

    fn handed(files: &[(&str, &str)]) -> HandedModelFiles {
        HandedModelFiles::picked(
            files
                .iter()
                .map(|(name, text)| ((*name).to_owned(), text.as_bytes().to_vec()))
                .collect(),
        )
    }

    fn read_handed(handed: HandedModelFiles, catalog: &ModelLibraryManager) -> Vec<ModelFileRead> {
        finished(&ModelFileReading::start_handed(handed, catalog.clone(), || {}).unwrap())
    }

    /// Files picked in a browser are read from their bytes: one another
    /// includes comes with it, kept where the include names it, what each
    /// holds is listed, and the library keeps every file. Picked again, it
    /// is refused by the name the project has.
    #[test]
    fn files_handed_over_become_libraries_that_keep_them() {
        let picked = handed(&[
            (
                "opa.lib",
                ".include 'parts/stage.inc'\n.subckt OPA INP INN OUT\nX1 INP OUT STAGE\n.ends\n",
            ),
            ("stage.inc", ".subckt STAGE A B\nR1 A B 1k\n.ends\n"),
            ("dx.mod", ".model DX D (IS=1e-14)\n"),
        ]);
        let mut catalog = ModelLibraryManager::new();
        let read = read_handed(picked.clone(), &catalog);
        let names = read
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>();
        assert_eq!(names, [Path::new("opa.lib"), Path::new("dx.mod")]);
        let opamp = read[0].outcome.as_ref().expect("the op-amp reads");
        assert_eq!(
            opamp.contents.includes,
            [(1, PathBuf::from("parts/stage.inc"))]
        );
        let library = opamp.library.clone().expect("it becomes a library");
        assert!(library.source_authority.uses_retained_bytes());
        assert_eq!(library.source_contents.len(), 2, "both files are kept");
        assert!(library.subcircuits.contains_key("OPA"));
        assert!(library.subcircuits.contains_key("STAGE"));

        catalog.add_library(library);
        let again = read_handed(picked, &catalog);
        let another = again[0].outcome.as_ref().expect("it is read again");
        let named = another
            .library
            .as_ref()
            .map(|library| library.name.as_str());
        assert_eq!(named, Some("opa.lib-2"), "under a name of its own");
        assert!(again[1].outcome.is_ok());
    }

    /// A file picked without one it includes says which, and reads once that
    /// one joins it.
    #[test]
    fn a_file_dropped_after_another_joins_it() {
        let alone = handed(&[("opa.lib", ".include 'stage.inc'\n")]);
        let catalog = ModelLibraryManager::new();
        let read = read_handed(alone.clone(), &catalog);
        let refused = read[0]
            .outcome
            .as_ref()
            .expect_err("its include is missing");
        assert!(
            refused.contains("'stage.inc', which is not among"),
            "{refused}"
        );

        let both = alone.with(handed(&[("stage.inc", ".model QX NPN\n")]));
        let read = read_handed(both, &catalog);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].outcome.as_ref().unwrap().contents.models.len(), 1);
    }

    /// A Verilog-A file handed over reads with the include handed over with
    /// it, and keeps the text of both for its cells to be made from.
    #[test]
    fn a_veriloga_file_handed_over_keeps_its_text() {
        let read = read_handed(
            handed(&[
                (
                    "gain.va",
                    "`include \"disciplines.vams\"\n`include \"gain.vh\"\nmodule gain(p, n);\n\
                     inout p, n; electrical p, n;\nanalog V(p, n) <+ `GAIN;\nendmodule\n",
                ),
                ("gain.vh", "`define GAIN 10\n"),
            ]),
            &ModelLibraryManager::new(),
        );
        assert_eq!(read.len(), 1, "the header comes with the file");
        let read = read[0].outcome.as_ref().expect("it reads");
        assert_eq!(read.contents.veriloga_modules, ["gain"]);
        let kept = read
            .handed_sources
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(kept, ["gain.va", "gain.vh"]);
    }

    /// A cancelled reading finishes with nothing.
    #[test]
    fn a_cancelled_reading_finishes_with_nothing() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/gf180mcu/models/sm141064.ngspice");
        let reading =
            ModelFileReading::start(vec![root.clone(), root], ModelLibraryManager::new(), || {})
                .unwrap();
        reading.cancel();
        assert!(finished(&reading).is_empty());
        assert!(reading.is_cancelled());
    }

    /// A linked op-amp file and the file it includes, copied into the
    /// project, keep their name, subcircuit and place in the lookup order,
    /// and the lookup finds the subcircuit in the copy, which reads no file
    /// on disk, rather than in a later file that defines it too.
    #[test]
    fn a_copied_file_keeps_its_name_and_its_subcircuits_resolve() {
        let folder = std::env::temp_dir().join(format!(
            "rspice-copied-model-file-{}-{}",
            std::process::id(),
            crate::time_compat::unix_epoch().as_nanos()
        ));
        std::fs::create_dir_all(folder.join("parts")).unwrap();
        let root = folder.join("opa.lib");
        std::fs::write(
            &root,
            ".include 'parts/stage.inc'\n.subckt OPA_FAST INP INN OUT\nX1 INP OUT STAGE\n.ends OPA_FAST\n",
        )
        .unwrap();
        std::fs::write(
            folder.join("parts/stage.inc"),
            ".subckt STAGE A B\nR1 A B 1k\n.ends STAGE\n",
        )
        .unwrap();
        let later = folder.join("later.lib");
        std::fs::write(
            &later,
            ".subckt OPA_FAST INP INN OUT\nR1 INP OUT 1k\n.ends OPA_FAST\n",
        )
        .unwrap();
        let mut manager = ModelLibraryManager::new();
        let name = manager.load_library_file(&root, None).unwrap();
        manager.load_library_file(&later, None).unwrap();
        let order = |manager: &ModelLibraryManager| {
            manager
                .lookup_order()
                .iter()
                .map(|library| library.name.clone())
                .collect::<Vec<_>>()
        };
        let before = order(&manager);

        manager.copy_library_into_project(&name).unwrap();
        std::fs::remove_dir_all(&folder).ok();
        assert_eq!(order(&manager), before);

        let library = manager.get_library(&name).expect("the copy keeps the name");
        assert!(library.source_authority.uses_retained_bytes());
        assert!(library.subcircuits.contains_key("OPA_FAST"));
        assert_eq!(library.source_contents.len(), 2, "both files are kept");
        let lookup = manager
            .model_lookup(&[], &rspice_vocabulary::product::ModelSections::chosen())
            .find(
                rspice_model_library::lookup::DefinitionKind::Subcircuit,
                "OPA_FAST",
                None,
            );
        let found = manager
            .library_found(&lookup)
            .expect("the copy defines the subcircuit");
        assert_eq!(found.name, name);
    }
}
