//! The data files XSPICE code models, `.VEC` cards and N-ports read, sealed
//! into a prepared run.
//!
//! Preparation finds every code-model parameter that names a data file
//! (`d_source` `input_file`, `d_vcd` `file`, the tables' `file`, ...), every
//! `.VEC` card's vector file and every N-port's Touchstone file through the
//! engine's own parameter
//! resolution, reads each file once under the run's resource limits and
//! binds its digest into the run's identity. The bytes
//! travel with the run, and whatever solves it registers them under the path
//! the model asks for, so the solve reads exactly what preparation read, with
//! or without a file system.
//!
//! A prepared run's deck is solved without a source path, so a model asks for
//! its path as the deck spells it. Preparation reads a relative path from the
//! root deck's directory, as a deck run from its own file resolves it.
//!
//! The tables independent sources read (`PWL FILE=`, `WAVEFILE=`) are sealed
//! the same way, beside the code models' files ([`tables`]), and so are the
//! files its automatic bridges are written in ([`bridges`]).

mod bridges;
mod tables;

pub(crate) use bridges::advice as bridge_file_advice;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use rspice_core::abort_signal::AbortSignal;
use rspice_core::engine::CodeModelDataFile;
use rspice_core::{ResourceKind, ResourceLimitError, ResourceLimits};
use rspice_vocabulary::product::ContentDigest;
use serde::{Deserialize, Serialize};

use crate::preparation::{PreparationError, PreparationStage};

/// One data file a deck reads, for whoever takes the deck elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeckDataFile {
    /// The path as the deck's cards name it.
    pub path: String,
    /// The file it was read from; none for one kept in memory, as a project
    /// keeps its own in the browser.
    pub read_from: Option<PathBuf>,
    /// What one kept in memory holds. A file's bytes are not kept: a
    /// recording may be long.
    kept: Option<Arc<[u8]>>,
}

impl DeckDataFile {
    fn new(path: &str, read_from: Option<&PathBuf>, bytes: impl FnOnce() -> Arc<[u8]>) -> Self {
        Self {
            path: path.to_owned(),
            read_from: read_from.cloned(),
            kept: read_from.is_none().then(bytes),
        }
    }

    /// What the file holds now; or why it cannot be read, naming it.
    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        match (&self.kept, &self.read_from) {
            (Some(kept), _) => Ok(kept.to_vec()),
            (None, Some(file)) => std::fs::read(file).map_err(|error| {
                format!(
                    "{} cannot be read: {error}",
                    rspice_core::display_source_path(file)
                )
            }),
            (None, None) => Ok(Vec::new()),
        }
    }
}

/// Every data file `deck`, with its includes read in, names: the tables of
/// its sources, its recordings, its N-ports' Touchstone files, its vector
/// files and those of its code models. They are found and read as a run
/// finds them, a relative path from `root`, the root deck's folder. Why one
/// cannot be read, in the run's words.
pub fn deck_data_files(
    deck: &str,
    root: Option<&Path>,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<DeckDataFile>, PreparationError> {
    let read = PreparedDataFiles::capture_with_hdl(deck, root, [], limits, abort)?;
    // A part family that has no bridge file is kept as an empty one.
    let files = read
        .files
        .iter()
        .filter(|file| file.read_from.is_some() || !file.contents.is_empty())
        .map(|file| {
            DeckDataFile::new(&file.path, file.read_from.as_ref(), || {
                Arc::from(file.contents.as_bytes())
            })
        });
    let tables = read.tables.iter().map(|table| {
        DeckDataFile::new(&table.path, table.read_from.as_ref(), || {
            Arc::clone(&table.bytes)
        })
    });
    let mut found = files.chain(tables).collect::<Vec<_>>();
    found.sort_by(|one, other| one.path.cmp(&other.path));
    found.dedup_by(|one, other| one.path == other.path);
    Ok(found)
}

/// One file's bytes under the path its code model reads.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedDataFile {
    /// The path exactly as the code model hands it to the data-file loader.
    path: String,
    contents: String,
    digest: ContentDigest,
    /// The host file preparation read. It names no part of the run, and a
    /// worker never receives it.
    #[serde(skip)]
    read_from: Option<PathBuf>,
}

impl PartialEq for SealedDataFile {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.digest == other.digest && self.contents == other.contents
    }
}

impl Eq for SealedDataFile {}

impl std::fmt::Debug for SealedDataFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SealedDataFile")
            .field("path", &self.path)
            .field("bytes", &self.contents.len())
            .field("digest", &self.digest)
            .finish()
    }
}

/// The code-model data files and source tables one prepared run reads, each
/// in path order.
///
/// Shared, not copied, by every task of the run. Deserialized files are
/// checked by [`Self::validate`] before a host registers them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PreparedDataFiles {
    files: Arc<[SealedDataFile]>,
    tables: Arc<[tables::SealedTable]>,
}

impl Serialize for PreparedDataFiles {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Encoded<'a> {
            files: &'a [SealedDataFile],
            #[serde(skip_serializing_if = "<[_]>::is_empty")]
            tables: &'a [tables::SealedTable],
        }
        Encoded {
            files: &self.files,
            tables: &self.tables,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PreparedDataFiles {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Encoded {
            files: Vec<SealedDataFile>,
            #[serde(default)]
            tables: Vec<tables::SealedTable>,
        }
        Encoded::deserialize(deserializer).map(|encoded| Self {
            files: encoded.files.into(),
            tables: encoded.tables.into(),
        })
    }
}

impl PreparedDataFiles {
    pub(crate) fn source_bytes(&self) -> usize {
        self.files
            .iter()
            .map(|file| file.contents.len())
            .chain(self.tables.iter().map(|table| table.bytes.len()))
            .fold(0, usize::saturating_add)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.tables.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn capture(
        deck: &str,
        root: Option<&Path>,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, PreparationError> {
        Self::capture_with_hdl(deck, root, [], limits, abort)
    }

    /// Find and read data files named by code models and SDF annotations.
    ///
    /// A relative path is read from `root`, the root deck's directory, and is
    /// refused with no root: a deck that is not a file of its own, or that
    /// came sealed without a file system. A file that cannot be read is
    /// refused, naming the instance, the parameter and the path, unless only
    /// an `.if` branch that no instance takes names it.
    pub(crate) fn capture_with_hdl<'a>(
        deck: &str,
        root: Option<&Path>,
        runtimes: impl IntoIterator<Item = &'a crate::veriloga::PreparedVerilogARuntimeSet>,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, PreparationError> {
        let mut files = BTreeMap::<String, SealedDataFile>::new();
        let mut total = 0usize;
        let mut named_files = discover(deck, limits, abort)?;
        for runtime in runtimes.into_iter().flat_map(|set| set.device_runtimes()) {
            PreparationError::check_abort(abort)?;
            if runtime.sdf_inputs.dynamic {
                return Err(PreparationError::new(
                    PreparationStage::SourceChecks,
                    format!(
                        "Module '{}' uses a dynamic $sdf_annotate input. Prepared runs need literal SDF and configuration file names to carry their bytes to the worker.",
                        runtime.module_name()
                    ),
                ));
            }
            named_files.extend(
                runtime
                    .sdf_inputs
                    .paths
                    .iter()
                    .map(|path| CodeModelDataFile {
                        instance: runtime.module_name().to_owned(),
                        parameter: Some("$sdf_annotate"),
                        path: path.clone(),
                        in_use: true,
                    }),
            );
        }
        for named in named_files {
            PreparationError::check_abort(abort)?;
            if files.contains_key(&named.path) {
                continue;
            }
            let (contents, read_from) = match read(&named, root, limits) {
                Ok(read) => read,
                Err(_) if !named.in_use => continue,
                Err(error) => return Err(error),
            };
            total = total.saturating_add(contents.len());
            PreparationError::check_limit(
                ResourceKind::DependencySourceBytes,
                total,
                limits.max_dependency_source_bytes,
            )?;
            files.insert(
                named.path.clone(),
                SealedDataFile {
                    digest: file_digest(&contents),
                    path: named.path,
                    contents,
                    read_from,
                },
            );
        }
        bridges::capture(deck, root, limits, &mut files, &mut total, abort)?;
        let tables = tables::capture(deck, root, limits, &mut total, abort)?;
        Ok(Self {
            files: files.into_values().collect(),
            tables: tables.into(),
        })
    }

    /// Refuse a deck a task solves whose code models name a file this run
    /// did not seal: a task's own deck can name one the run's deck does not.
    pub(crate) fn cover(
        &self,
        deck: &str,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(), PreparationError> {
        for named in discover(deck, limits, abort)? {
            if named.in_use && !self.files.iter().any(|file| file.path == named.path) {
                return Err(PreparationError::new(
                    PreparationStage::SourceChecks,
                    format!(
                        "The netlist reads a code-model data file that is not kept with the run: {}",
                        describe(&named)
                    ),
                ));
            }
        }
        bridges::cover(&self.files, deck, limits, abort)?;
        tables::cover(&self.tables, deck, limits, abort)
    }

    /// Check carried files against their digests and the run's limits.
    pub(crate) fn validate(&self, limits: ResourceLimits) -> Result<(), String> {
        let mut paths = HashSet::new();
        let mut total = 0usize;
        for file in self.files.iter() {
            if file.path.is_empty() {
                return Err("A code-model data file kept with the run has no path".into());
            }
            if !paths.insert(file.path.as_str()) {
                return Err(format!(
                    "Code-model data file '{}' is kept with the run twice",
                    file.path
                ));
            }
            if file.digest != file_digest(&file.contents) {
                return Err(format!(
                    "Code-model data file '{}' changed after the run kept it",
                    file.path
                ));
            }
            ResourceLimitError::ensure(
                ResourceKind::ExternalDataBytes,
                file.contents.len(),
                limits.max_external_data_bytes,
            )
            .map_err(|error| error.to_string())?;
            total = total.saturating_add(file.contents.len());
        }
        tables::validate(&self.tables, limits, &mut total)?;
        ResourceLimitError::ensure(
            ResourceKind::DependencySourceBytes,
            total,
            limits.max_dependency_source_bytes,
        )
        .map_err(|error| error.to_string())
    }

    /// What the run's identity binds: each path and the digest of its bytes.
    pub(crate) fn digest(&self) -> ContentDigest {
        let entries = self
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.digest))
            .collect::<Vec<_>>();
        if self.tables.is_empty() {
            return rspice_vocabulary::canonical::content_digest(
                "rspice.prepared-code-model-data-files/v1",
                &serde_json::to_vec(&entries).expect("data-file entries serialize"),
            );
        }
        let tables = self
            .tables
            .iter()
            .map(|table| (table.path.as_str(), table.digest))
            .collect::<Vec<_>>();
        rspice_vocabulary::canonical::content_digest(
            "rspice.prepared-data-files-and-tables/v1",
            &serde_json::to_vec(&(entries, tables)).expect("data-file entries serialize"),
        )
    }

    /// The host files preparation read, for a host that must not overwrite
    /// them.
    pub(crate) fn host_paths(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .filter_map(|file| file.read_from.clone())
            .chain(
                self.tables
                    .iter()
                    .filter_map(|table| table.read_from.clone()),
            )
            .collect()
    }

    /// Register the files for the code models of a run that solves while
    /// the hold lasts.
    ///
    /// Runs in one process share the registry, so a path one run holds is
    /// held again by a run with the same bytes, and refused to a run with
    /// different ones. The last hold to drop unregisters the file.
    pub(crate) fn hold(&self, limits: ResourceLimits) -> Result<HeldDataFiles, String> {
        if self.is_empty() {
            return Ok(HeldDataFiles {
                paths: Vec::new(),
                tables: Vec::new(),
            });
        }
        self.validate(limits)?;
        let mut leases = leases();
        let mut paths = Vec::with_capacity(self.files.len());
        for file in self.files.iter() {
            if let Err(error) = acquire(&mut leases, file, limits) {
                release(&mut leases, &paths);
                return Err(error);
            }
            paths.push(file.path.clone());
        }
        match tables::hold(&self.tables) {
            Ok(tables) => Ok(HeldDataFiles { paths, tables }),
            Err(error) => {
                release(&mut leases, &paths);
                Err(error)
            }
        }
    }
}

/// A run's data files and tables, registered until this drops.
#[must_use = "the files are unregistered when the hold drops"]
pub(crate) struct HeldDataFiles {
    paths: Vec<String>,
    tables: Vec<String>,
}

impl Drop for HeldDataFiles {
    fn drop(&mut self) {
        if !self.paths.is_empty() {
            release(&mut leases(), &self.paths);
        }
        tables::release(&self.tables);
    }
}

struct Lease {
    digest: ContentDigest,
    holders: usize,
}

fn leases() -> MutexGuard<'static, HashMap<String, Lease>> {
    static LEASES: OnceLock<Mutex<HashMap<String, Lease>>> = OnceLock::new();
    LEASES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn acquire(
    leases: &mut HashMap<String, Lease>,
    file: &SealedDataFile,
    limits: ResourceLimits,
) -> Result<(), String> {
    match leases.get_mut(&file.path) {
        Some(lease) if lease.digest == file.digest => {
            lease.holders += 1;
            Ok(())
        }
        Some(_) => Err(format!(
            "Code-model data file '{}' is held by another running simulation with different contents",
            file.path
        )),
        None => {
            rspice_core::xspice::register_data_file_with_limits(
                file.path.clone(),
                file.contents.clone(),
                limits,
            )?;
            leases.insert(
                file.path.clone(),
                Lease {
                    digest: file.digest,
                    holders: 1,
                },
            );
            Ok(())
        }
    }
}

fn release(leases: &mut HashMap<String, Lease>, paths: &[String]) {
    for path in paths {
        let Some(lease) = leases.get_mut(path) else {
            continue;
        };
        lease.holders -= 1;
        if lease.holders == 0 {
            leases.remove(path);
            // Unregistering only fails when the registry's generation counter
            // is exhausted, and then nothing can be registered either.
            let _ = rspice_core::xspice::unregister_data_file(path);
        }
    }
}

fn file_digest(contents: &str) -> ContentDigest {
    rspice_vocabulary::canonical::content_digest(
        "rspice.code-model-data-file/v1",
        contents.as_bytes(),
    )
}

/// The text of the file `named` names and the host file it was read from: the
/// copy the engine keeps in memory under that path, which a project's own
/// Touchstone file is in the browser, else the file itself, a relative one
/// from `root`.
fn read(
    named: &CodeModelDataFile,
    root: Option<&Path>,
    limits: ResourceLimits,
) -> Result<(String, Option<PathBuf>), PreparationError> {
    let refuse = |host: Option<&Path>, error: rspice_core::resource::ResourceReadError| match error
    {
        rspice_core::resource::ResourceReadError::ResourceLimit(error) => {
            PreparationError::from_parse(
                PreparationStage::SourceChecks,
                &describe(named),
                rspice_core::netlist::ParseError::ResourceLimit(error).into(),
            )
        }
        rspice_core::resource::ResourceReadError::Io(error) => {
            let place = host.map_or_else(String::new, |host| {
                // Collected again, so the path has one kind of separator.
                format!(" from {}", host.components().collect::<PathBuf>().display())
            });
            PreparationError::new(
                PreparationStage::SourceChecks,
                format!("{}, which cannot be read{place}: {error}", describe(named)),
            )
        }
    };
    if let Some(kept) = rspice_core::device::pwl_file::registered_table(&named.path) {
        let text = ResourceLimitError::ensure(
            ResourceKind::ExternalDataBytes,
            kept.bytes().len(),
            limits.max_external_data_bytes,
        )
        .map_err(rspice_core::resource::ResourceReadError::ResourceLimit)
        .and_then(|()| {
            String::from_utf8(kept.bytes().to_vec()).map_err(|error| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, error.utf8_error()).into()
            })
        })
        .map_err(|error| refuse(None, error))?;
        return Ok((text, None));
    }
    let path = Path::new(&named.path);
    let host = match root {
        Some(root) => root.join(path),
        None if path.is_absolute() => path.to_owned(),
        None => {
            return Err(PreparationError::new(
                PreparationStage::SourceChecks,
                format!(
                    "{}, and this deck has no folder of its own to read it from",
                    describe(named)
                ),
            ));
        }
    };
    let (text, _) = rspice_core::resource::read_utf8_file_limited_with_metadata(
        &host,
        ResourceKind::ExternalDataBytes,
        limits.max_external_data_bytes,
    )
    .map_err(|error| refuse(Some(&host), error))?;
    Ok((text, Some(host)))
}

/// What reads the file, a model card or an instance, and the file as the deck
/// names it.
fn describe(named: &CodeModelDataFile) -> String {
    let (kind, name) = match named.instance.strip_prefix(".model ") {
        Some(model) => ("model", model),
        None => ("instance", named.instance.as_str()),
    };
    match named.parameter {
        Some(parameter) => format!("{kind} '{name}' reads {parameter}=\"{}\"", named.path),
        None => format!(
            "{kind} '{name}' names the Touchstone file \"{}\"",
            named.path
        ),
    }
}

/// The words a deck that names a data file spells: `.vec`, an N-port's
/// keywords, and the type of each code model with a parameter that names a
/// data file, lowercased; with the bytes, in either case, that one of them
/// starts with.
struct DataFileWords {
    words: Vec<String>,
    starts: [bool; 256],
}

fn data_file_words() -> &'static DataFileWords {
    static WORDS: OnceLock<DataFileWords> = OnceLock::new();
    WORDS.get_or_init(|| {
        let registry = rspice_core::xspice::CodeModelRegistry::with_builtins();
        let words: Vec<String> = [".vec", "tstonefile", "ylin", "nport"]
            .into_iter()
            .map(str::to_owned)
            .chain(
                registry
                    .model_names()
                    .into_iter()
                    .filter(|name| {
                        registry
                            .get(name)
                            .is_some_and(|model| !model.input_data_file_parameters().is_empty())
                    })
                    .map(str::to_ascii_lowercase),
            )
            .filter(|word| !word.is_empty())
            .collect();
        let mut starts = [false; 256];
        for word in &words {
            let first = word.as_bytes()[0];
            starts[usize::from(first.to_ascii_lowercase())] = true;
            starts[usize::from(first.to_ascii_uppercase())] = true;
        }
        DataFileWords { words, starts }
    })
}

/// Whether `deck` spells, in any case, a word a deck that names a data file
/// spells ([`data_file_words`]). One pass over the deck that copies nothing:
/// a large deck is not put in lower case and searched once per word.
fn may_name_data_files(deck: &str) -> bool {
    let DataFileWords { words, starts } = data_file_words();
    let bytes = deck.as_bytes();
    bytes.iter().enumerate().any(|(at, byte)| {
        starts[usize::from(*byte)]
            && words.iter().any(|word| {
                bytes
                    .get(at..at + word.len())
                    .is_some_and(|text| text.eq_ignore_ascii_case(word.as_bytes()))
            })
    })
}

/// The files that `deck`'s code models, vector cards, N-ports, sources and
/// automatic bridges name, a relative one from `root`. Whether each is there
/// is not asked, and a deck that cannot be read names none.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn files_named(deck: &str, root: &Path, limits: ResourceLimits) -> Vec<PathBuf> {
    let abort = &rspice_core::abort_signal::NoAbort;
    let models = discover(deck, limits, abort)
        .map(|named| named.into_iter().map(|named| named.path).collect());
    let tables = tables::named_tables(deck, limits, abort)
        .map(|named| named.into_iter().map(|named| named.path).collect());
    let bridges = bridges::files_named(deck, limits, abort);
    [models, tables, bridges]
        .into_iter()
        .flat_map(|named: Result<Vec<String>, _>| {
            named.unwrap_or_else(|error| {
                log::info!("the data files of a netlist could not be found: {error}");
                Vec::new()
            })
        })
        .map(|named| root.join(named))
        .collect()
}

/// The data files `deck`'s code models name, as the engine resolves them
/// when it solves the deck: without a source path.
fn discover(
    deck: &str,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<CodeModelDataFile>, PreparationError> {
    // A code model is named by its type on a `.model` card, a vector file by
    // a `.vec` card and an N-port by its keyword or its card's TSTONEFILE, so
    // a deck that spells none of them needs no parse.
    if !may_name_data_files(deck) {
        return Ok(Vec::new());
    }
    let netlist = rspice_core::Netlist::parse_with_options_and_abort(
        deck,
        rspice_core::netlist::NetlistParseOptions {
            resource_limits: limits,
            ..Default::default()
        },
        abort,
    )
    .map_err(|error| {
        PreparationError::from_parse(
            PreparationStage::SourceChecks,
            "The netlist could not be read to find the data files its code models read",
            error,
        )
    })?;
    rspice_core::Engine::new(rspice_core::SimulationConfig {
        resource_limits: limits,
        ..Default::default()
    })
    .code_model_data_files_with_abort(&netlist, abort)
    .map_err(|error| {
        PreparationError::from_simulation(
            PreparationStage::SourceChecks,
            "The data files the netlist's code models read could not be found",
            error.into(),
        )
    })
}

// Each test writes its deck and data files to a host directory and prepares
// it through the native resolver, which a browser build does not have.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
