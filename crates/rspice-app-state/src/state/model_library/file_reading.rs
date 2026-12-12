//! Reading model files off the interface thread.
//!
//! Add model file…, Simulate's Add file… and the Library folders source read
//! files through this one reader: each file on a worker thread, with the
//! number read so far for a progress line and a Cancel the worker checks
//! between files and inside each read. A file is read by the engine's include
//! reader, so what it lists is what a run reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rspice_core::library::LibParseResult;

use super::{ModelLibrary, ModelLibraryManager, ModelType};
use crate::state::MAX_PROJECT_CODE_SOURCE_BYTES;
use crate::state::workspace::{ImportClosure, resolve_veriloga_import};

/// One definition a file holds that a run passes over, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedDefinition {
    /// The `.model` or `.subckt`, when the file names it.
    pub name: Option<String>,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    pub reason: String,
}

/// What one model file holds, as a run reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelFileContents {
    /// Each model with its type, once, in the order the file first defines
    /// it, in any section.
    pub models: Vec<(String, ModelType)>,
    /// Each subcircuit, once, in the order the file first defines it.
    pub subcircuits: Vec<String>,
    /// The sections a `.lib` card can choose, as the file spells them.
    pub sections: Vec<String>,
    /// The Verilog-A modules of the file, or of the files it names with
    /// `.hdl`.
    pub veriloga_modules: Vec<String>,
    /// Definitions a run passes over. An encrypted one is named as such and
    /// never read.
    pub skipped: Vec<SkippedDefinition>,
    /// Every other file it reads, depth first from the file itself, each
    /// with its depth below the file: its include tree.
    pub includes: Vec<(usize, PathBuf)>,
    /// A Verilog-A file's includes, each found beside it, supplied by the
    /// compiler or missing, and the top modules it declares: what its cells
    /// are made from.
    pub veriloga: Option<ImportClosure>,
}

impl ModelFileContents {
    /// Whether the project copies the file rather than linking it, unless
    /// the engineer says otherwise: a file with no sections and no includes
    /// of other files travels with the project; a process library stays
    /// where its other files are.
    #[must_use]
    pub fn copied_by_default(&self) -> bool {
        self.sections.is_empty() && self.includes.is_empty()
    }

    /// What `result`, the reading of `root`, holds.
    #[must_use]
    pub fn of(root: &Path, result: &LibParseResult) -> Self {
        let mut models = Vec::new();
        let mut seen_models = BTreeSet::new();
        let mut subcircuits = Vec::new();
        let mut seen_subcircuits = BTreeSet::new();
        let scopes = std::iter::once((&result.top_level_models, &result.top_level_subcircuits))
            .chain(
                result
                    .sections
                    .iter()
                    .map(|section| (&section.models, &section.subcircuits)),
            );
        for (scope_models, scope_subcircuits) in scopes {
            for model in scope_models {
                if seen_models.insert(model.name.to_ascii_lowercase()) {
                    models.push((model.name.clone(), ModelType::from_name(&model.spice_type)));
                }
            }
            for subcircuit in scope_subcircuits {
                if seen_subcircuits.insert(subcircuit.name.to_ascii_lowercase()) {
                    subcircuits.push(subcircuit.name.clone());
                }
            }
        }
        let mut skipped = result
            .encrypted
            .iter()
            .map(|block| SkippedDefinition {
                name: block.name.clone(),
                file: block.file.clone(),
                line: Some(block.line),
                reason: "it is encrypted, and RSpice does not decrypt vendor models".to_owned(),
            })
            .collect::<Vec<_>>();
        skipped.extend(
            result
                .errors
                .iter()
                .filter(|error| error.definition.is_some())
                .map(|error| SkippedDefinition {
                    name: error.definition.clone(),
                    file: error.file.clone(),
                    line: error.line,
                    reason: error.message.clone(),
                }),
        );
        let veriloga_modules = result
            .resolved_sources
            .iter()
            .filter(|source| is_veriloga(&source.path))
            .flat_map(|source| veriloga_module_names(&source.content))
            .collect();
        Self {
            models,
            subcircuits,
            sections: result
                .section_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            veriloga_modules,
            skipped,
            includes: include_tree(root, result),
            veriloga: None,
        }
    }
}

/// The files `root` reads, depth first, each under the first file that
/// names it, with its depth below `root`.
fn include_tree(root: &Path, result: &LibParseResult) -> Vec<(usize, PathBuf)> {
    let mut tree = Vec::new();
    let mut placed = BTreeSet::from([root.to_path_buf()]);
    let mut stack = vec![(0usize, root.to_path_buf())];
    while let Some((depth, owner)) = stack.pop() {
        if depth > 0 {
            tree.push((depth, owner.clone()));
        }
        let mut children = result
            .resolved_dependencies
            .iter()
            .filter(|edge| edge.owner == owner)
            .map(|edge| edge.target.clone())
            .filter(|target| placed.insert(target.clone()))
            .collect::<Vec<_>>();
        children.dedup();
        stack.extend(children.into_iter().rev().map(|child| (depth + 1, child)));
    }
    tree
}

fn is_veriloga(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["va", "vams"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// The modules a Verilog-A source declares, in order: each `module` or
/// `macromodule` keyword outside a comment, with the name after it.
fn veriloga_module_names(text: &str) -> Vec<String> {
    let mut code = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("//") {
            rest = after.find('\n').map_or("", |end| &after[end..]);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.find("*/").map_or("", |end| &after[end + 2..]);
            code.push(' ');
        } else {
            let next = rest.chars().next().unwrap_or(' ');
            code.push(next);
            rest = &rest[next.len_utf8()..];
        }
    }
    let mut words = code
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '\\'))
        .filter(|word| !word.is_empty());
    let mut names = Vec::new();
    while let Some(word) = words.next() {
        if (word == "module" || word == "macromodule")
            && let Some(name) = words.next()
        {
            names.push(name.to_owned());
        }
    }
    names
}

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
    })
}

/// A Verilog-A file read the way File > Import reads it: its includes, from
/// the files beside it, and the top modules the whole declares. A file whose
/// includes are all there and that still does not parse is not read; one
/// missing an include is, so the sheet can say which.
fn read_veriloga_file(path: &Path) -> Result<ReadModelFile, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("it could not be read: {error}"))?;
    let text = rspice_core::netlist::decode_source_bytes(&bytes)
        .map_err(|error| format!("it is not text: {error}"))?;
    let root = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "it has no file name".to_owned())?;
    let folder = path.parent().map(Path::to_path_buf);
    let mut files = BTreeMap::from([(root.clone(), text)]);
    let closure = resolve_veriloga_import(&root, &mut files, &|logical| {
        read_beside(folder.as_deref(), logical)
    });
    let veriloga_modules = match (&closure.modules, closure.missing().next()) {
        (Ok(modules), _) => modules.iter().map(|module| module.name.clone()).collect(),
        (Err(reason), None) => return Err(format!("it cannot be read: {reason}")),
        (Err(_), Some(_)) => Vec::new(),
    };
    Ok(ReadModelFile {
        contents: ModelFileContents {
            veriloga_modules,
            veriloga: Some(closure),
            ..ModelFileContents::default()
        },
        library: None,
    })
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
        Self::start_listing(move || paths, catalog, finished)
    }

    /// Read the model files in `folders`, the folders of Preferences >
    /// Libraries, as [`Self::start`] reads picked files: each folder is
    /// listed on the worker thread too. A file whose extension no model file
    /// is written under is passed over, and so is a folder that is not there.
    pub fn start_in_folders(
        folders: Vec<PathBuf>,
        catalog: ModelLibraryManager,
        finished: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_listing(move || model_files_in(&folders), catalog, finished)
    }

    fn start_listing(
        list: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
        catalog: ModelLibraryManager,
        finished: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let reading = Self {
            total: Arc::new(AtomicUsize::new(0)),
            done: Arc::new(AtomicUsize::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            outcome: Arc::new(Mutex::new(None)),
        };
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
                        read_model_file(&catalog, &path, &worker.cancel)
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

/// The model files directly in each of `folders`, in name order, folder by
/// folder: the files written under a model file's extension or Verilog-A's.
#[must_use]
pub fn model_files_in(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        let mut found = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .filter(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        let extension = extension.to_ascii_lowercase();
                        rspice_core::netlist::MODEL_SOURCE_EXTENSIONS.contains(&extension.as_str())
                            || matches!(extension.as_str(), "va" | "vams")
                    })
            })
            .collect::<Vec<_>>();
        found.sort();
        files.extend(found);
    }
    files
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
        for name in ["b.lib", "a.MOD", "c.va", "notes.pdf", "nested/d.lib"] {
            std::fs::write(folder.join(name), ".model d1 D\n").unwrap();
        }
        let files = model_files_in(&[folder.clone(), folder.join("missing")]);
        let names = files
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        std::fs::remove_dir_all(&folder).ok();
        assert_eq!(names, ["a.MOD", "b.lib", "c.va"]);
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

    #[test]
    fn veriloga_modules_are_named_outside_comments() {
        let text = "// module commented\n/* module hidden */\n`include \"disciplines.vams\"\nmodule opamp(inp, inn, out);\nendmodule\nmacromodule buf(a, b);\nendmodule\n";
        assert_eq!(veriloga_module_names(text), ["opamp", "buf"]);
    }

    #[test]
    fn a_process_library_is_linked_and_a_single_file_copied() {
        let single = ModelFileContents {
            models: vec![("d1".to_owned(), ModelType::Diode)],
            ..ModelFileContents::default()
        };
        assert!(single.copied_by_default());
        let sectioned = ModelFileContents {
            sections: vec!["tt".to_owned()],
            ..ModelFileContents::default()
        };
        assert!(!sectioned.copied_by_default());
        let including = ModelFileContents {
            includes: vec![(1, PathBuf::from("devices.inc"))],
            ..ModelFileContents::default()
        };
        assert!(!including.copied_by_default());
    }
}
