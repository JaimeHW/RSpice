//! Model library file reader
//!
//! A library file is read through the engine's include reader
//! ([`IncludeProcessor`]), so its `.include` and `.lib file section` cards
//! resolve, and its sections hold, exactly what a run reads:
//! - the top level lists what the file reads with no section selected, as
//!   `.include` reads it;
//! - each section lists what `.lib file section` reads, including what the
//!   section reaches through other sections of the same file or of others;
//! - a definition a run skips (a card that fails to parse, an encrypted block,
//!   a second definition of a name in its scope) is reported with its file,
//!   line and reason.
//!
//! # Format Overview
//! ```text
//! .lib TT
//! .model nmos nmos level=54 ...
//! .lib 'this_file.lib' shared
//! .endl TT
//!
//! .lib shared
//! .model pmos pmos level=54 ...
//! .endl shared
//! ```

use crate::source_location::display_source_path;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::encrypted::{EncryptedDefinition, excise_encrypted};
use super::manager::ModelType;
use crate::abort_signal::{AbortReader, AbortSignal, NoAbort};
use crate::netlist::IncludeProcessor;
use crate::netlist::include::ExpandedSourceItem;
use crate::netlist::lexer::parse_spice_value_complete;
use crate::resource::{
    ResourceKind, ResourceLimitError, ResourceLimits, ResourceReadError, read_bytes_limited,
};

/// The message an interrupted library read carries; the only signal a caller
/// downstream of `io::Error` has that the failure was a cancellation.
const LIBRARY_READ_CANCELLED: &str = "library parsing aborted";

/// The name an in-memory source is read under, in the folder its includes
/// resolve from. It names no file on disk.
const IN_MEMORY_SOURCE_NAME: &str = "__rspice_in_memory_library__";

fn ensure_library_parse_not_aborted(abort: &dyn AbortSignal) -> io::Result<()> {
    if abort.is_aborted() {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            LIBRARY_READ_CANCELLED,
        ))
    } else {
        Ok(())
    }
}

fn resource_read_error_to_io(error: ResourceReadError) -> io::Error {
    match error {
        ResourceReadError::Io(error) => error,
        ResourceReadError::ResourceLimit(error) => {
            io::Error::new(io::ErrorKind::InvalidData, error)
        }
    }
}

fn read_library_file_bytes_limited(
    path: &Path,
    resource: ResourceKind,
    limit: usize,
    abort: &dyn AbortSignal,
) -> io::Result<Vec<u8>> {
    ensure_library_parse_not_aborted(abort)?;
    let file = std::fs::File::open(path)?;
    let metadata_bytes = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
    ResourceLimitError::ensure(resource, metadata_bytes, limit)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut reader = AbortReader::new(file, abort, LIBRARY_READ_CANCELLED);
    read_bytes_limited(&mut reader, resource, limit).map_err(|error| {
        if reader.was_cancelled() {
            io::Error::new(io::ErrorKind::Interrupted, LIBRARY_READ_CANCELLED)
        } else {
            resource_read_error_to_io(error)
        }
    })
}

//=============================================================================
// Library Section (Corner)
//=============================================================================

/// A named section within a .lib file (typically a process corner)
#[derive(Debug, Clone)]
pub struct LibSection {
    /// Section name (e.g., "TT", "FF", "SS", "SF", "FS")
    pub name: String,
    /// Models defined in this section
    pub models: Vec<ParsedModel>,
    /// Subcircuits defined in this section
    pub subcircuits: Vec<ParsedSubcircuit>,
}

impl LibSection {
    /// Create a new empty section
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            models: Vec::new(),
            subcircuits: Vec::new(),
        }
    }
}

//=============================================================================
// Parsed Model with Parameters
//=============================================================================

/// A fully parsed model with all parameters extracted
#[derive(Debug, Clone)]
pub struct ParsedModel {
    /// Model name
    pub name: String,
    /// Model type (NMOS, PMOS, D, NPN, etc.)
    pub model_type: ModelType,
    /// Exact normalized SPICE model type token from the source card.
    pub spice_type: String,
    /// SPICE level parameter (e.g., 54 for BSIM4)
    pub level: Option<u32>,
    /// Version parameter
    pub version: Option<f64>,
    /// All model parameters as key-value pairs
    pub parameters: HashMap<String, f64>,
    /// Original parameter strings (for non-numeric values)
    pub string_params: HashMap<String, String>,
    /// Description from comments
    pub description: Option<String>,
    /// Source file path
    pub source_file: Option<PathBuf>,
    /// Line number in source file
    pub source_line: Option<usize>,

    //=========================================================================
    // Model Binning Parameters (for PDK geometry-based selection)
    //=========================================================================
    /// Minimum channel length for this bin (meters)
    pub lmin: Option<f64>,
    /// Maximum channel length for this bin (meters)
    pub lmax: Option<f64>,
    /// Minimum channel width for this bin (meters)
    pub wmin: Option<f64>,
    /// Maximum channel width for this bin (meters)
    pub wmax: Option<f64>,
}

impl ParsedModel {
    /// Create a new parsed model
    pub fn new(name: impl Into<String>, model_type: ModelType) -> Self {
        Self {
            name: name.into(),
            model_type,
            spice_type: match model_type {
                ModelType::Diode => "D",
                ModelType::NpnBjt => "NPN",
                ModelType::PnpBjt => "PNP",
                ModelType::Nmos => "NMOS",
                ModelType::Pmos => "PMOS",
                ModelType::Njfet => "NJF",
                ModelType::Pjfet => "PJF",
                ModelType::Resistor => "R",
                ModelType::Capacitor => "C",
                ModelType::Other => "OTHER",
            }
            .to_owned(),
            level: None,
            version: None,
            parameters: HashMap::new(),
            string_params: HashMap::new(),
            description: None,
            source_file: None,
            source_line: None,
            lmin: None,
            lmax: None,
            wmin: None,
            wmax: None,
        }
    }

    /// Get a parameter value, returning default if not found
    pub fn get_param(&self, name: &str) -> Option<f64> {
        // Case-insensitive lookup
        let name_lower = name.to_lowercase();
        self.parameters
            .iter()
            .find(|(k, _)| k.to_lowercase() == name_lower)
            .map(|(_, v)| *v)
    }
}

//=============================================================================
// Parsed Subcircuit
//=============================================================================

/// A fully parsed subcircuit with content
#[derive(Debug, Clone)]
pub struct ParsedSubcircuit {
    /// Subcircuit name
    pub name: String,
    /// Pin names in order
    pub pins: Vec<String>,
    /// PSpice `OPTIONAL:` pins, after `pins`, each with the node an instance
    /// that leaves it out takes: `("DPWR", "$G_DPWR")`.
    pub optional_pins: Vec<(String, String)>,
    /// Parameters with default values
    pub parameters: HashMap<String, f64>,
    /// Exact source tokens for every parameter default, including expressions
    /// and quoted strings that cannot be reduced to a numeric constant.
    pub parameter_defaults: HashMap<String, String>,
    /// Full subcircuit content (for expansion)
    pub content: String,
    /// Description from comments
    pub description: Option<String>,
    /// Source file path
    pub source_file: Option<PathBuf>,
    /// One-based physical line containing the `.SUBCKT` declaration.
    pub source_line: Option<usize>,
}

impl ParsedSubcircuit {
    /// Take the plain-number `.param` defaults its body sets as this
    /// subcircuit's parameters, when its `.subckt` line declares none: SKY130
    /// declares a transistor's `w`, `l`, `nf` and `mult` that way, and
    /// ngspice lets an `X` line set them. A default that is an expression is
    /// a value the body works out, not one an instance sets, so it is left
    /// out.
    fn adopt_body_parameter_defaults(&mut self, body: &[String]) {
        // The parameters of a subcircuit defined inside are its own.
        let mut depth = 0_usize;
        for card in body {
            if LibParser::directive_rest(card, ".subckt").is_some() {
                depth += 1;
            } else if LibParser::directive_rest(card, ".ends").is_some() {
                depth = depth.saturating_sub(1);
            }
            let Some(rest) = LibParser::directive_rest(card, ".param").filter(|_| depth < 2) else {
                continue;
            };
            for (key, value) in LibParser::param_assignments(rest) {
                if let Ok(number) = LibParser::parse_spice_number(&value) {
                    self.parameter_defaults.entry(key.clone()).or_insert(value);
                    self.parameters.entry(key).or_insert(number);
                }
            }
        }
    }

    /// Create a new parsed subcircuit
    pub fn new(name: impl Into<String>, pins: Vec<String>) -> Self {
        Self {
            name: name.into(),
            pins,
            optional_pins: Vec::new(),
            parameters: HashMap::new(),
            parameter_defaults: HashMap::new(),
            content: String::new(),
            description: None,
            source_file: None,
            source_line: None,
        }
    }
}

//=============================================================================
// Library Parser
//=============================================================================

/// Reader for model library files: what a file defines, per section, as a
/// run reads it.
pub struct LibParser {
    /// Folder an in-memory source's `.include` and `.lib` cards resolve from.
    base_dir: PathBuf,
    /// Byte and include-depth policy for the sources read.
    resource_limits: ResourceLimits,
    /// Collected sections
    sections: Vec<LibSection>,
    /// Models outside any section (top-level)
    top_level_models: Vec<ParsedModel>,
    /// Subcircuits outside any section
    top_level_subcircuits: Vec<ParsedSubcircuit>,
    /// Parse errors encountered
    errors: Vec<ParseError>,
    /// Encrypted definitions and blocks refused while parsing
    encrypted: Vec<EncryptedDefinition>,
    /// Exact sources read, unique by path, the root first.
    resolved_sources: Vec<ResolvedLibSource>,
    resolved_source_paths: HashSet<PathBuf>,
    /// Each path a source names and the file it resolved to.
    resolved_dependencies: Vec<ResolvedLibDependency>,
    resolved_dependency_targets: HashMap<(PathBuf, String), PathBuf>,
}

/// Parse error information
#[derive(Debug, Clone)]
pub struct ParseError {
    /// Error message
    pub message: String,
    /// File where error occurred
    pub file: Option<PathBuf>,
    /// Line number (1-indexed)
    pub line: Option<usize>,
    /// The `.model` or `.subckt` this error belongs to. `None` when it
    /// concerns the file or its dependencies, which no single definition
    /// can be skipped to recover from.
    pub definition: Option<String>,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.file, self.line) {
            (Some(file), Some(line)) => {
                write!(
                    f,
                    "{}:{}: {}",
                    display_source_path(file),
                    line,
                    self.message
                )
            }
            (Some(file), None) => write!(f, "{}: {}", display_source_path(file), self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

/// One library root a reading starts from.
struct LibraryRoot {
    /// The path the reading starts from.
    path: PathBuf,
    /// The file a definition read from the root names: the root's path, or
    /// none for a source read from memory.
    attribution: Option<PathBuf>,
    bytes: Arc<[u8]>,
    text: Arc<str>,
}

/// Where the exact bytes of each source a reading reached come from.
enum RetainedBytes<'a> {
    /// Read again from disk, and refused unless they decode to the text the
    /// reading used.
    Disk { limit: usize },
    /// The authenticated bytes the caller supplied, by path.
    Given(&'a HashMap<PathBuf, Arc<[u8]>>),
}

impl RetainedBytes<'_> {
    fn bytes(&self, path: &Path, text: &str) -> Result<Arc<[u8]>, String> {
        match self {
            Self::Given(sources) => Ok(sources
                .get(path)
                .cloned()
                .unwrap_or_else(|| Arc::from(text.as_bytes()))),
            Self::Disk { limit } => {
                let bytes = read_library_file_bytes_limited(
                    path,
                    ResourceKind::DependencySourceBytes,
                    *limit,
                    &NoAbort,
                )
                .map_err(|error| {
                    format!("Failed to read '{}': {error}", display_source_path(path))
                })?;
                if crate::netlist::decode_source_bytes(&bytes).is_ok_and(|decoded| decoded == text)
                {
                    Ok(Arc::from(bytes))
                } else {
                    Err(format!(
                        "'{}' changed while it was read; read the file again",
                        display_source_path(path)
                    ))
                }
            }
        }
    }
}

impl LibParser {
    /// Create a reader. `base_dir` is the folder an in-memory source's own
    /// `.include` and `.lib` cards resolve from; a file's resolve from the
    /// file, as a run resolves them.
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
            resource_limits: ResourceLimits::default(),
            sections: Vec::new(),
            top_level_models: Vec::new(),
            top_level_subcircuits: Vec::new(),
            errors: Vec::new(),
            encrypted: Vec::new(),
            resolved_sources: Vec::new(),
            resolved_source_paths: HashSet::new(),
            resolved_dependencies: Vec::new(),
            resolved_dependency_targets: HashMap::new(),
        }
    }

    /// Apply resource limits to subsequent file and authenticated-closure parses.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_resource_limits(mut self, limits: ResourceLimits) -> Self {
        self.resource_limits = limits;
        self
    }

    /// Parse a .lib file and return the result
    pub fn parse_file(&mut self, path: impl AsRef<Path>) -> io::Result<LibParseResult> {
        self.parse_file_with_abort(path, &NoAbort)
    }

    /// Parse a `.lib` file with cooperative cancellation.
    ///
    /// The parser returns [`io::ErrorKind::Interrupted`] on cancellation and
    /// never returns a partially parsed result as success.
    pub fn parse_file_with_abort(
        &mut self,
        path: impl AsRef<Path>,
        abort: &dyn AbortSignal,
    ) -> io::Result<LibParseResult> {
        self.reset_parse_state();
        ensure_library_parse_not_aborted(abort)?;
        let path = std::fs::canonicalize(path.as_ref())?;
        let bytes = read_library_file_bytes_limited(
            &path,
            ResourceKind::NetlistBytes,
            self.resource_limits.max_netlist_bytes,
            abort,
        )?;
        let text = crate::netlist::decode_source_bytes(&bytes)?;
        let processor = IncludeProcessor::new(&path).with_resource_limits(self.resource_limits);
        let retained = RetainedBytes::Disk {
            limit: self.resource_limits.max_dependency_source_bytes,
        };
        self.read_library(
            processor,
            LibraryRoot {
                attribution: Some(path.clone()),
                path,
                bytes: Arc::from(bytes),
                text: Arc::from(text),
            },
            &retained,
            abort,
        )?;
        Ok(self.build_result())
    }

    /// Parse library content held in memory. Its `.include` and `.lib file
    /// section` cards resolve from the reader's base folder; its own
    /// definitions name no file.
    pub fn parse_string(&mut self, content: &str) -> LibParseResult {
        self.reset_parse_state();
        let path = self.base_dir.join(IN_MEMORY_SOURCE_NAME);
        let processor = IncludeProcessor::new(&path).with_resource_limits(self.resource_limits);
        let retained = RetainedBytes::Disk {
            limit: self.resource_limits.max_dependency_source_bytes,
        };
        self.read_library(
            processor,
            LibraryRoot {
                path,
                attribution: None,
                bytes: Arc::from(content.as_bytes()),
                text: Arc::from(content),
            },
            &retained,
            &NoAbort,
        )
        .expect("NoAbort cannot cancel string parsing");
        self.build_result()
    }

    /// Parse one source on its own: its own cards and sections, with no
    /// dependency followed, so nothing outside `content` is read and every
    /// error and line number in the result is that source's own.
    pub(crate) fn parse_single_source(path: &Path, content: &str) -> LibParseResult {
        Self::read_single_source(Some(path), content)
    }

    fn read_single_source(path: Option<&Path>, content: &str) -> LibParseResult {
        let (content, encrypted) = excise_encrypted(content, path);
        let file = path.map(Arc::<Path>::from);
        let mut cards = CardReader::default();
        match super::adapt_spectre_model_library(path.unwrap_or_else(|| Path::new("")), &content) {
            Ok(adapted) => cards.read(join_continuations(adapted.lines().enumerate().map(
                |(index, text)| SourceLine {
                    file: file.clone(),
                    line: index + 1,
                    text: text.to_owned(),
                },
            ))),
            Err(error) => cards.errors.push(ParseError {
                message: error.message,
                file: path.map(Path::to_path_buf),
                line: Some(error.line),
                definition: None,
            }),
        }
        LibParseResult {
            sections: cards.sections,
            top_level_models: cards.top_level_models,
            top_level_subcircuits: cards.top_level_subcircuits,
            errors: cards.errors,
            encrypted,
            resolved_sources: Vec::new(),
            resolved_dependencies: Vec::new(),
        }
    }

    /// Parse a complete authenticated source closure without consulting the
    /// host filesystem. Every dependency must resolve through the exact
    /// retained `(owner, normalized literal) -> target` edge supplied by the
    /// caller. The result preserves each parsed model's member path and source
    /// line just like [`Self::parse_file`].
    pub fn parse_authenticated_closure(
        &mut self,
        root: impl Into<PathBuf>,
        sources: impl IntoIterator<Item = (PathBuf, Vec<u8>)>,
        dependencies: impl IntoIterator<Item = ResolvedLibDependency>,
    ) -> Result<LibParseResult, String> {
        self.reset_parse_state();
        let root = root.into();
        let mut retained = HashMap::new();
        let mut texts = Vec::new();
        let mut authenticated_source_bytes = 0usize;
        for (path, bytes) in sources {
            ResourceLimitError::ensure(
                ResourceKind::NetlistBytes,
                bytes.len(),
                self.resource_limits.max_netlist_bytes,
            )
            .map_err(|error| error.to_string())?;
            authenticated_source_bytes = authenticated_source_bytes.saturating_add(bytes.len());
            ResourceLimitError::ensure(
                ResourceKind::DependencySourceBytes,
                authenticated_source_bytes,
                self.resource_limits.max_dependency_source_bytes,
            )
            .map_err(|error| error.to_string())?;
            let text = crate::netlist::decode_source_bytes(&bytes).map_err(|error| {
                format!(
                    "'{}' is not text RSpice can read: {error}",
                    display_source_path(&path)
                )
            })?;
            if retained
                .insert(path.clone(), Arc::<[u8]>::from(bytes))
                .is_some()
            {
                return Err(format!(
                    "the model file lists '{}' twice among the files it reads",
                    display_source_path(&path)
                ));
            }
            texts.push((path, text));
        }
        let root_bytes = retained.get(&root).cloned().ok_or_else(|| {
            format!(
                "the files read do not include the model file itself, '{}'",
                display_source_path(&root)
            )
        })?;
        let root_text = texts
            .iter()
            .find_map(|(path, text)| (path == &root).then(|| Arc::<str>::from(text.as_str())))
            .unwrap_or_else(|| Arc::from(""));
        let edges = dependencies
            .into_iter()
            .map(|dependency| crate::netlist::SealedSourceEdge {
                owner: dependency.owner,
                requested_path: dependency.requested_path,
                target: dependency.target,
            })
            .collect::<Vec<_>>();
        let bundle = crate::netlist::SealedSourceBundle::try_new_with_edges(texts, edges)
            .map_err(|error| error.to_string())?;
        let processor =
            IncludeProcessor::new_sealed(&root, bundle).with_resource_limits(self.resource_limits);
        self.read_library(
            processor,
            LibraryRoot {
                attribution: Some(root.clone()),
                path: root,
                bytes: root_bytes,
                text: root_text,
            },
            &RetainedBytes::Given(&retained),
            &NoAbort,
        )
        .expect("NoAbort cannot cancel authenticated parsing");
        Ok(self.build_result())
    }

    fn reset_parse_state(&mut self) {
        self.resolved_sources.clear();
        self.resolved_source_paths.clear();
        self.resolved_dependencies.clear();
        self.resolved_dependency_targets.clear();
        self.sections.clear();
        self.top_level_models.clear();
        self.top_level_subcircuits.clear();
        self.errors.clear();
        self.encrypted.clear();
    }

    /// Read `root` through `processor`, the engine's include reader, as a run
    /// reads it: the top level with no section selected and each section the
    /// root defines, each listing what it reads; every source the reading
    /// reached with its exact bytes; every path a source names and the file
    /// it resolved to; and every definition a run skips.
    fn read_library(
        &mut self,
        processor: IncludeProcessor,
        root: LibraryRoot,
        retained: &RetainedBytes<'_>,
        abort: &dyn AbortSignal,
    ) -> io::Result<()> {
        let mut processor = processor.reading_sources_through(super::importable_source_text);
        if root.attribution.is_some() {
            self.record_source(
                root.path.clone(),
                Arc::clone(&root.bytes),
                Arc::clone(&root.text),
            );
        }
        self.note_skipped_definitions(&root.path, root.attribution.as_deref(), &root.text);
        let reading =
            match processor.read_library_with_abort(&root.path, Arc::clone(&root.text), abort) {
                Ok(reading) => reading,
                Err(crate::netlist::ParseWithAbortError::Aborted) => return Err(cancelled()),
                Err(crate::netlist::ParseWithAbortError::Parse(error)) => {
                    self.push_error(ParseError {
                        message: error.to_string(),
                        file: None,
                        line: None,
                        definition: None,
                    });
                    return Ok(());
                }
            };

        let mut files = SourceFiles::default();
        let mut top_level_lines = HashSet::<(Option<usize>, usize)>::new();
        let mut top_level_failure = None;
        let mut veriloga = Vec::<(PathBuf, usize, String)>::new();
        for (section, read) in reading.selections {
            ensure_library_parse_not_aborted(abort)?;
            let expanded = match read {
                Ok(expanded) => expanded,
                Err(error) => {
                    let error = error.to_string();
                    let message = match &section {
                        // What stops the top level stops every section.
                        Some(_) if top_level_failure.as_ref() == Some(&error) => continue,
                        Some(name) => format!("Section {name} cannot be read: {error}"),
                        None => {
                            top_level_failure = Some(error.clone());
                            error
                        }
                    };
                    self.push_error(ParseError {
                        message,
                        file: None,
                        line: None,
                        definition: None,
                    });
                    continue;
                }
            };
            let mut lines = Vec::new();
            for item in expanded.items {
                let ExpandedSourceItem::Line { text, origin } = item else {
                    continue;
                };
                let number = origin.path.map(|path| files.number(path)).filter(|number| {
                    root.attribution.is_some() || **files.path(*number) != *root.path
                });
                let file = number.map(|number| Arc::clone(files.path(number)));
                let key = (number, origin.line);
                if section.is_none() {
                    top_level_lines.insert(key);
                } else if top_level_lines.contains(&key) {
                    continue;
                }
                if let Some(include) = crate::netlist::parse_veriloga_source_directive(&text) {
                    let owner = file
                        .as_deref()
                        .map_or_else(|| root.path.clone(), Path::to_path_buf);
                    veriloga.push((
                        owner,
                        origin.line,
                        include.file_path.to_string_lossy().into_owned(),
                    ));
                }
                lines.push(SourceLine {
                    file,
                    line: origin.line,
                    text,
                });
            }
            let mut cards = CardReader::default();
            cards.read(join_continuations(lines));
            let mut models = cards.top_level_models;
            let mut subcircuits = cards.top_level_subcircuits;
            for nested in cards.sections {
                models.extend(nested.models);
                subcircuits.extend(nested.subcircuits);
            }
            match section {
                None => {
                    self.top_level_models = models;
                    self.top_level_subcircuits = subcircuits;
                }
                Some(name) => self.sections.push(LibSection {
                    name,
                    models,
                    subcircuits,
                }),
            }
            for error in cards.errors {
                self.push_error(error);
            }
        }

        // A Verilog-A source a selection names is part of the closure; its
        // text belongs to the Verilog-A compiler, not to this reader.
        let spice_dependencies = processor.resolved_dependencies().len();
        let mut named_veriloga = HashSet::new();
        for (owner, line, literal) in veriloga {
            if !named_veriloga.insert((owner.clone(), literal.clone())) {
                continue;
            }
            match processor.read_verilog_source_with_abort(&owner, line, &literal, abort) {
                Ok(_) => {}
                Err(crate::netlist::ParseWithAbortError::Aborted) => return Err(cancelled()),
                Err(crate::netlist::ParseWithAbortError::Parse(error)) => {
                    let file = (root.attribution.is_some() || owner != root.path).then_some(owner);
                    self.push_error(ParseError {
                        message: format!("Verilog-A source '{literal}' cannot be read: {error}"),
                        file,
                        line: Some(line),
                        definition: None,
                    });
                }
            }
        }

        let in_memory_root = root.attribution.is_none().then_some(root.path.as_path());
        for (index, dependency) in processor.resolved_dependencies().iter().enumerate() {
            let target = dependency.resolved_path().to_path_buf();
            if Some(dependency.owner_path()) != in_memory_root
                && let Err(message) = self.record_resolved_dependency(
                    dependency.owner_path().to_path_buf(),
                    dependency.requested_path(),
                    target.clone(),
                )
            {
                self.push_error(ParseError {
                    message,
                    file: Some(dependency.owner_path().to_path_buf()),
                    line: Some(dependency.directive_line()),
                    definition: None,
                });
            }
            if self.resolved_source_paths.contains(&target) {
                continue;
            }
            match retained.bytes(&target, dependency.source()) {
                Ok(bytes) => {
                    self.record_source(target.clone(), bytes, Arc::from(dependency.source()));
                }
                Err(message) => {
                    self.push_error(ParseError {
                        message,
                        file: None,
                        line: None,
                        definition: None,
                    });
                    continue;
                }
            }
            if index < spice_dependencies {
                self.note_skipped_definitions(&target, Some(&target), dependency.source());
            }
        }
        Ok(())
    }

    /// Note the definitions of the source at `path` that a run skips: a card
    /// that fails to parse, an encrypted block, and every definition of a
    /// subcircuit after the first in its scope. Each names `attribution` as
    /// its file.
    fn note_skipped_definitions(&mut self, path: &Path, attribution: Option<&Path>, text: &str) {
        let single = Self::parse_single_source(path, text);
        let file = attribution.map(Path::to_path_buf);
        for error in single.errors {
            if error.definition.is_some() {
                self.push_error(ParseError {
                    file: file.clone(),
                    ..error
                });
            }
        }
        for mut block in single.encrypted {
            block.file.clone_from(&file);
            self.encrypted.push(block);
        }
        let scopes = std::iter::once(&single.top_level_subcircuits)
            .chain(single.sections.iter().map(|section| &section.subcircuits));
        for subcircuits in scopes {
            let mut first = HashMap::<String, Option<usize>>::new();
            for subcircuit in subcircuits {
                match first.entry(subcircuit.name.to_ascii_lowercase()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(subcircuit.source_line);
                    }
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        self.push_error(ParseError {
                            message: format!(
                                "Subcircuit {} is defined again; the definition at line {} is kept",
                                subcircuit.name,
                                entry
                                    .get()
                                    .map_or_else(|| "unknown".to_owned(), |line| line.to_string())
                            ),
                            file: file.clone(),
                            line: subcircuit.source_line,
                            definition: Some(subcircuit.name.clone()),
                        });
                    }
                }
            }
        }
    }

    fn push_error(&mut self, error: ParseError) {
        if !self.errors.iter().any(|known| {
            known.file == error.file && known.line == error.line && known.message == error.message
        }) {
            self.errors.push(error);
        }
    }

    fn record_source(&mut self, path: PathBuf, bytes: Arc<[u8]>, content: Arc<str>) {
        if self.resolved_source_paths.insert(path.clone()) {
            self.resolved_sources.push(ResolvedLibSource {
                path,
                bytes,
                content,
            });
        }
    }

    fn record_resolved_dependency(
        &mut self,
        owner: PathBuf,
        requested_path: &str,
        target: PathBuf,
    ) -> Result<(), String> {
        let requested_path = crate::netlist::normalize_source_path_literal(requested_path)
            .map_err(|error| error.to_string())?;
        let key = (owner.clone(), requested_path.clone());
        if let Some(existing) = self.resolved_dependency_targets.get(&key) {
            if existing != &target {
                return Err(format!(
                    "Conflicting dependency resolution for normalized path '{}' in '{}': '{}' and '{}'",
                    requested_path,
                    display_source_path(&owner),
                    display_source_path(existing),
                    display_source_path(&target)
                ));
            }
            return Ok(());
        }

        self.resolved_dependency_targets.insert(key, target.clone());
        self.resolved_dependencies.push(ResolvedLibDependency {
            owner,
            requested_path,
            target,
        });
        Ok(())
    }
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, LIBRARY_READ_CANCELLED)
}

/// The files a reading's lines come from, numbered as they are first met. A
/// file's lines come in runs, so a line's file is nearly always the last
/// line's, and is found by that.
#[derive(Default)]
struct SourceFiles {
    paths: Vec<Arc<Path>>,
    numbers: HashMap<PathBuf, usize>,
    last: usize,
}

impl SourceFiles {
    fn number(&mut self, path: PathBuf) -> usize {
        // Compared as written: reading a path's parts costs more than the line.
        if self
            .paths
            .get(self.last)
            .is_none_or(|last| last.as_os_str() != path.as_os_str())
        {
            let next = self.paths.len();
            self.last = *self.numbers.entry(path).or_insert_with_key(|path| {
                self.paths.push(Arc::from(path.as_path()));
                next
            });
        }
        self.last
    }

    fn path(&self, number: usize) -> &Arc<Path> {
        &self.paths[number]
    }
}

/// One physical line a reading read, with the file and line it came from.
struct SourceLine {
    file: Option<Arc<Path>>,
    line: usize,
    text: String,
}

/// One card: a line with its `+` continuations joined, numbered by its
/// first line. A card ends at an unquoted `;`, as it does for every
/// simulator that reads these files; QSPICE and LTspice model files annotate
/// their parameters that way.
struct Card {
    file: Option<Arc<Path>>,
    line: usize,
    text: String,
}

/// Joins each card's `+` lines to it. A comment or a blank line between a
/// card and its continuations does not end the card, as no simulator ends
/// one there: GF180's `pmos_6p0` card heads its parameter groups with
/// `***** Flag Parameter ***` lines. A comment a continuation follows is
/// inside the card and is dropped; one the next card follows comes after the
/// card it closes, so it still describes that next card.
fn join_continuations(lines: impl IntoIterator<Item = SourceLine>) -> Vec<Card> {
    let mut cards = Vec::new();
    let mut current: Option<Card> = None;
    let mut comments_after_current = Vec::new();
    for SourceLine { file, line, text } in lines {
        let trimmed = if text.trim_start().starts_with('*') {
            text.trim()
        } else {
            crate::netlist::strip_semicolon_comment(&text).trim()
        };
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('*') {
            let comment = Card {
                file,
                line,
                text: trimmed.to_owned(),
            };
            if current.is_some() {
                comments_after_current.push(comment);
            } else {
                cards.push(comment);
            }
        } else if trimmed.starts_with('+') {
            comments_after_current.clear();
            let card = current.get_or_insert_with(|| Card {
                file,
                line,
                text: String::new(),
            });
            card.text.push(' ');
            card.text.push_str(trimmed.trim_start_matches('+').trim());
        } else {
            cards.extend(current.take());
            cards.append(&mut comments_after_current);
            current = Some(Card {
                file,
                line,
                text: trimmed.to_owned(),
            });
        }
    }
    cards.extend(current);
    cards.append(&mut comments_after_current);
    cards
}

/// What a run of cards defines: the models and subcircuits at the top level
/// and in each `.lib name` ... `.endl` section the cards open, and each
/// definition that fails. A card naming another source is not followed.
#[derive(Default)]
struct CardReader {
    sections: Vec<LibSection>,
    top_level_models: Vec<ParsedModel>,
    top_level_subcircuits: Vec<ParsedSubcircuit>,
    errors: Vec<ParseError>,
}

/// The subcircuit whose `.ends` is still to come. One defined inside it is
/// part of its text and no part of the file's own.
struct OpenSubcircuit {
    subcircuit: ParsedSubcircuit,
    content: Vec<String>,
    /// How many `.subckt` cards are open, its own among them.
    depth: usize,
}

impl CardReader {
    /// Report `subcircuit` as one no `.ends` closes.
    fn never_closed(&mut self, subcircuit: ParsedSubcircuit) {
        let start_line = subcircuit.source_line.unwrap_or(0);
        self.errors.push(ParseError {
            message: format!(
                ".subckt {} at line {} is not closed by .ends",
                subcircuit.name, start_line
            ),
            file: subcircuit.source_file,
            line: Some(start_line),
            definition: Some(subcircuit.name),
        });
    }

    fn read(&mut self, cards: Vec<Card>) {
        let path_of = |file: &Option<Arc<Path>>| file.as_deref().map(Path::to_path_buf);
        let mut current_section: Option<(LibSection, Option<Arc<Path>>, usize)> = None;
        let mut open_subcircuit: Option<OpenSubcircuit> = None;
        // The end of a `.subckt` that failed: its cards are skipped up to
        // there, so none of them leak into the enclosing scope.
        let mut skipped_to = 0_usize;
        let texts = cards
            .iter()
            .map(|card| card.text.as_str())
            .collect::<Vec<_>>();
        let mut last_comment = String::new();
        // Where the comment paragraph last grew. A card's description is the
        // whole paragraph above it, so a comment on the very next line joins
        // the paragraph and one after a gap starts the next. Taking only the
        // paragraph's last line left a card described by the tail of a
        // sentence that began two lines up.
        let mut comment_at: Option<(Option<Arc<Path>>, usize)> = None;

        for (index, card) in cards.iter().enumerate() {
            let line = card.text.as_str();
            if line.is_empty() || index < skipped_to {
                continue;
            }

            // Track comments for descriptions
            if line.starts_with('*') {
                let comment = line.trim_start_matches('*').trim();
                let continues_paragraph = comment_at.as_ref().is_some_and(|(file, previous)| {
                    *file == card.file && previous + 1 == card.line
                });
                if !continues_paragraph {
                    last_comment.clear();
                }
                if !comment.is_empty() && !comment.starts_with('=') {
                    if !last_comment.is_empty() {
                        last_comment.push(' ');
                    }
                    last_comment.push_str(comment);
                }
                comment_at = Some((card.file.clone(), card.line));
                continue;
            }

            let upper = line.to_uppercase();

            // A two-argument `.lib <file> <section>` names another source; a
            // one-argument `.lib <section>` opens an inline section. Use the
            // netlist parser's established tokenization so quoted paths and
            // directive boundaries stay consistent.
            if let Some((name_or_path, external_section)) =
                crate::netlist::parse_lib_directive(line)
            {
                if external_section.is_none() {
                    if let Some((section, start_file, start_line)) = current_section.take() {
                        self.errors.push(ParseError {
                            message: format!(
                                ".lib {} at line {} is not closed by .endl before a new .lib section",
                                section.name, start_line
                            ),
                            file: path_of(&start_file),
                            line: Some(start_line),
                            definition: None,
                        });
                        self.sections.push(section);
                    }
                    current_section =
                        Some((LibSection::new(name_or_path), card.file.clone(), card.line));
                }
                last_comment.clear();
                continue;
            }

            // Handle .endl section end
            if upper.starts_with(".ENDL") {
                if let Some((section, _, _)) = current_section.take() {
                    self.sections.push(section);
                }
                continue;
            }

            // An `.include`, or a Verilog-A source for the Verilog-A
            // compiler, names another source.
            if crate::netlist::parse_include_directive(line).is_some()
                || crate::netlist::parse_veriloga_source_directive(line).is_some()
            {
                continue;
            }

            // Handle .subckt start
            if LibParser::directive_rest(line, ".subckt").is_some() {
                if let Some(open) = open_subcircuit.as_mut() {
                    open.content.push(line.to_string());
                    open.depth += 1;
                    continue;
                }
                let taken = super::extent::definition_lines(&texts, index);
                match LibParser::parse_subckt_start(line, card.line) {
                    Ok(mut subckt) => {
                        subckt.description = if last_comment.is_empty() {
                            None
                        } else {
                            Some(last_comment.clone())
                        };
                        subckt.source_file = path_of(&card.file);
                        if taken.closed {
                            open_subcircuit = Some(OpenSubcircuit {
                                subcircuit: subckt,
                                content: vec![line.to_string()],
                                depth: 1,
                            });
                        } else {
                            self.never_closed(subckt);
                            skipped_to = taken.lines.end;
                        }
                    }
                    Err(message) => {
                        self.errors.push(ParseError {
                            message,
                            file: path_of(&card.file),
                            line: Some(card.line),
                            definition: Some(LibParser::definition_name(line)),
                        });
                        skipped_to = taken.lines.end;
                    }
                }
                last_comment.clear();
                continue;
            }

            // Handle .ends
            if LibParser::directive_rest(line, ".ends").is_some() {
                if let Some(open) = open_subcircuit.as_mut() {
                    open.content.push(line.to_string());
                    open.depth -= 1;
                }
                if let Some(OpenSubcircuit {
                    subcircuit: mut subckt,
                    content,
                    ..
                }) = open_subcircuit.take_if(|open| open.depth == 0)
                {
                    subckt.content = content.join("\n");
                    if subckt.parameter_defaults.is_empty() {
                        subckt.adopt_body_parameter_defaults(&content);
                    }

                    let scope = match current_section.as_mut() {
                        Some((section, _, _)) => &mut section.subcircuits,
                        None => &mut self.top_level_subcircuits,
                    };
                    // A definition read twice (a file included twice) is
                    // one definition.
                    if !scope.iter().any(|existing| {
                        existing.source_file == subckt.source_file
                            && existing.source_line == subckt.source_line
                    }) {
                        scope.push(subckt);
                    }
                }
                continue;
            }

            // Inside subcircuit - collect content
            if let Some(open) = open_subcircuit.as_mut() {
                open.content.push(line.to_string());
                continue;
            }

            // Handle .model. Match the complete directive token so a vendor
            // extension such as `.modelcheck` is not mistaken for a model.
            if LibParser::directive_rest(line, ".model").is_some() {
                match LibParser::parse_model_line(line) {
                    Ok(mut model) => {
                        model.description = if last_comment.is_empty() {
                            None
                        } else {
                            Some(last_comment.clone())
                        };
                        model.source_file = path_of(&card.file);
                        model.source_line = Some(card.line);

                        let scope = match current_section.as_ref() {
                            Some((section, _, _)) => &section.models,
                            None => &self.top_level_models,
                        };
                        let first = scope
                            .iter()
                            .find(|existing| existing.name.eq_ignore_ascii_case(&model.name));
                        if first.is_some_and(|existing| {
                            existing.source_file == model.source_file
                                && existing.source_line == model.source_line
                        }) {
                            last_comment.clear();
                            continue;
                        }
                        let original = first.map(|existing| {
                            match (&existing.source_file, existing.source_line) {
                                (file, Some(line)) if *file == model.source_file => {
                                    format!("line {line}")
                                }
                                (Some(file), Some(line)) => {
                                    format!("{}:{line}", display_source_path(file))
                                }
                                _ => "an earlier line".to_owned(),
                            }
                        });
                        if let Some(original) = original {
                            self.errors.push(ParseError {
                                message: format!(
                                    "Duplicate .model name '{}' in the same scope (first declared at {original})",
                                    model.name
                                ),
                                file: path_of(&card.file),
                                line: Some(card.line),
                                definition: Some(model.name.clone()),
                            });
                        } else if let Some((section, _, _)) = current_section.as_mut() {
                            section.models.push(model);
                        } else {
                            self.top_level_models.push(model);
                        }
                    }
                    Err(message) => self.errors.push(ParseError {
                        message,
                        file: path_of(&card.file),
                        line: Some(card.line),
                        definition: Some(LibParser::definition_name(line)),
                    }),
                }
                last_comment.clear();
            }
        }

        if let Some((section, start_file, start_line)) = current_section {
            self.errors.push(ParseError {
                message: format!(
                    ".lib {} at line {} is not closed by .endl",
                    section.name, start_line
                ),
                file: path_of(&start_file),
                line: Some(start_line),
                definition: None,
            });
        }
    }
}

impl LibParser {
    /// Parse .subckt start line
    fn parse_subckt_start(line: &str, line_number: usize) -> Result<ParsedSubcircuit, String> {
        // Format: .SUBCKT name pin1 pin2 ... [param1=val1 ...]
        let rest = Self::directive_rest(line, ".subckt")
            .ok_or_else(|| "Expected a .subckt directive".to_owned())?;
        let header = super::parser::split_library_subcircuit_header(rest)
            .map_err(|message| format!(".subckt {message}"))?;
        let name = header.name;
        if header.parenthesized_ports.is_none() && header.tail.is_empty() {
            return Err(format!(".subckt '{name}' is missing its formal-port list"));
        }

        let mut fields = vec![name.to_owned()];
        let parenthesized_port_count = if let Some(formals) = header.parenthesized_ports {
            let formal_fields = Self::tokenize_subcircuit_header(formals);
            let count = formal_fields.len();
            fields.extend(formal_fields);
            fields.extend(Self::tokenize_subcircuit_header(header.tail));
            Some(count)
        } else {
            fields.extend(Self::tokenize_subcircuit_header(header.tail));
            None
        };
        let name = fields[0].to_string();

        let mut pins = Vec::new();
        let mut params = HashMap::new();
        let mut parameter_defaults = HashMap::new();
        let mut index = 1;
        if let Some(port_count) = parenthesized_port_count {
            for field in fields.iter().skip(1).take(port_count) {
                if super::parser::is_subcircuit_params_marker(field)
                    || super::parser::is_subcircuit_optional_marker(field)
                    || field.contains(['=', '(', ')'])
                {
                    return Err(format!(
                        ".subckt '{name}' parenthesized formal-port list may contain only ports"
                    ));
                }
                pins.push(field.to_string());
            }
            index += port_count;
        } else {
            while index < fields.len() {
                let field = fields[index].as_str();
                if super::parser::is_subcircuit_params_marker(field)
                    || super::parser::is_subcircuit_optional_marker(field)
                    || field.contains('=')
                    || matches!(fields.get(index + 1).map(String::as_str), Some("="))
                {
                    break;
                }
                if field.contains(['(', ')']) {
                    return Err(format!(
                        ".subckt '{name}' parentheses around formal ports must form one balanced outer pair"
                    ));
                }
                pins.push(field.to_string());
                index += 1;
            }
        }

        let mut optional_pins = Vec::new();
        while index < fields.len() {
            let field = fields[index].as_str();
            if super::parser::is_subcircuit_params_marker(field) {
                index += 1;
                continue;
            }
            if super::parser::is_subcircuit_optional_marker(field) {
                index += 1;
                // The deck parser's reading, so a catalog part's optional
                // pins are the ones a deck instantiating it binds.
                crate::netlist::read_subckt_optional_ports(
                    &fields,
                    &mut index,
                    crate::config::ExpressionDialect::Ngspice,
                    &mut optional_pins,
                )
                .map_err(|message| format!(".subckt '{name}': {message}"))?;
                continue;
            }

            let assignment = if let Some((key, value)) = field.split_once('=') {
                if value.is_empty() && index + 1 < fields.len() {
                    index += 1;
                    Some((key, fields[index].as_str()))
                } else {
                    Some((key, value))
                }
            } else if index + 2 < fields.len() && fields[index + 1] == "=" {
                let value = fields[index + 2].as_str();
                index += 2;
                Some((field, value))
            } else {
                None
            };

            if let Some((key, value)) = assignment {
                let key = key.trim();
                let value = value.trim();
                if !key.is_empty() && !value.is_empty() {
                    parameter_defaults.insert(key.to_string(), value.to_string());
                    if let Ok(value) = Self::parse_spice_number(value) {
                        params.insert(key.to_string(), value);
                    }
                }
            }
            index += 1;
        }

        let mut subckt = ParsedSubcircuit::new(name, pins);
        subckt.optional_pins = optional_pins;
        subckt.parameters = params;
        subckt.parameter_defaults = parameter_defaults;
        subckt.source_line = Some(line_number);
        Ok(subckt)
    }

    /// The `name = value` pairs of a `.param` card's text after the
    /// directive, `a=1 b = {a*2}`, each name with its value as written. A
    /// pair with no name is left out.
    fn param_assignments(rest: &str) -> Vec<(String, String)> {
        let fields = Self::tokenize_subcircuit_header(rest);
        let mut pairs = Vec::new();
        let mut index = 0;
        while index < fields.len() {
            let (key, value) = match fields[index].split_once('=') {
                Some((key, "")) => {
                    index += 1;
                    (key, fields.get(index).map(String::as_str).unwrap_or(""))
                }
                Some((key, value)) => (key, value),
                None if fields.get(index + 1).is_some_and(|field| field == "=") => {
                    index += 2;
                    (
                        fields[index - 2].as_str(),
                        fields.get(index).map(String::as_str).unwrap_or(""),
                    )
                }
                None => {
                    index += 1;
                    continue;
                }
            };
            index += 1;
            let (key, value) = (key.trim(), value.trim());
            if !key.is_empty() {
                pairs.push((key.to_owned(), value.to_owned()));
            }
        }
        pairs
    }

    /// Split one folded `.SUBCKT` header while keeping quoted, braced, and
    /// parenthesized parameter expressions intact.
    fn tokenize_subcircuit_header(header: &str) -> Vec<String> {
        let mut fields = Vec::new();
        let mut current = String::new();
        let mut quote = None;
        let mut brace_depth = 0usize;
        let mut paren_depth = 0usize;

        for character in header.chars() {
            // A quote runs to the next of its kind, as the deck lexer reads
            // it; a backslash inside one is text.
            if let Some(delimiter) = quote {
                current.push(character);
                if character == delimiter {
                    quote = None;
                }
                continue;
            }
            match character {
                '\'' | '"' => {
                    quote = Some(character);
                    current.push(character);
                }
                '{' => {
                    brace_depth += 1;
                    current.push(character);
                }
                '}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    current.push(character);
                }
                '(' => {
                    paren_depth += 1;
                    current.push(character);
                }
                ')' => {
                    paren_depth = paren_depth.saturating_sub(1);
                    current.push(character);
                }
                character
                    if (character.is_whitespace() || character == ',')
                        && brace_depth == 0
                        && paren_depth == 0 =>
                {
                    if !current.is_empty() {
                        fields.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(character),
            }
        }
        if !current.is_empty() {
            fields.push(current);
        }
        fields
    }

    /// Return the text following one complete, case-insensitive directive
    /// token. Prefix lookalikes are intentionally not accepted.
    /// The name a `.model` or `.subckt` card declares, read without parsing
    /// the rest of the card, so a card that fails to parse is still reported
    /// by name.
    fn definition_name(line: &str) -> String {
        line.split_whitespace()
            .nth(1)
            .map(|name| name.split('(').next().unwrap_or(name))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| line.split_whitespace().next().unwrap_or_default())
            .to_owned()
    }

    fn directive_rest<'a>(line: &'a str, directive: &str) -> Option<&'a str> {
        let line = line.trim();
        let token_end = line.find(char::is_whitespace).unwrap_or(line.len());
        line[..token_end]
            .eq_ignore_ascii_case(directive)
            .then(|| line[token_end..].trim())
    }

    /// Parse .model line with full parameter extraction.
    fn parse_model_line(line: &str) -> Result<ParsedModel, String> {
        // Format: .MODEL name type (param1=val1 param2=val2 ...)
        // or:     .MODEL name type param1=val1 param2=val2 ...
        let rest = Self::directive_rest(line, ".model")
            .ok_or_else(|| "Expected a .model directive".to_owned())?;
        let name_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let name = rest[..name_end].trim();
        if name.is_empty() {
            return Err(".model declaration is missing its model name".to_owned());
        }

        let after_name = rest[name_end..].trim_start();
        if after_name.is_empty() {
            return Err(format!(".model '{name}' is missing its device model type"));
        }
        let type_end = after_name
            .find(|character: char| character.is_whitespace() || character == '(')
            .unwrap_or(after_name.len());
        let type_str = &after_name[..type_end];
        if type_str.is_empty() {
            return Err(format!(".model '{name}' is missing its device model type"));
        }
        if type_str.chars().any(|character| {
            character.is_control() || matches!(character, '=' | ',' | ')' | '{' | '}')
        }) {
            return Err(format!(
                ".model '{name}' has an invalid device model type '{type_str}'"
            ));
        }
        let parameter_text = after_name[type_end..].trim();

        let model_type = ModelType::from_spice_type(type_str);
        let mut model = ParsedModel::new(name.to_owned(), model_type);
        model.spice_type = type_str.to_ascii_uppercase();

        if !parameter_text.is_empty() {
            let parameter_text = if parameter_text.starts_with('(') {
                Self::strip_model_parameter_parentheses(parameter_text)?
            } else {
                parameter_text
            };
            Self::parse_model_parameters(parameter_text, &mut model)?;
        }

        // Extract level and version. A type that names no device family is a
        // Verilog-A module's, and LEVEL there is a parameter of the module:
        // IHP SG13G2's PSP 103 cards set `level = 103.60`.
        let names_a_module = model.model_type == ModelType::Other;
        if model.string_params.contains_key("level") && !names_a_module {
            return Err(format!(
                ".model '{}' LEVEL must be a non-negative integer",
                model.name
            ));
        }
        model.level = match model.get_param("level") {
            Some(level) if level >= 0.0 && level.fract() == 0.0 && level <= f64::from(u32::MAX) => {
                Some(level as u32)
            }
            Some(_) if names_a_module => None,
            Some(_) => {
                return Err(format!(
                    ".model '{}' LEVEL must be a non-negative integer in the u32 range",
                    model.name
                ));
            }
            None => None,
        };
        model.version = model.get_param("version");

        // Extract binning parameters (PDK geometry-based model selection)
        // These are critical for foundry PDKs like TSMC, GF, etc.
        model.lmin = model.get_param("lmin");
        model.lmax = model.get_param("lmax");
        model.wmin = model.get_param("wmin");
        model.wmax = model.get_param("wmax");

        Ok(model)
    }

    /// Remove one complete pair of outer parameter-list parentheses.
    fn strip_model_parameter_parentheses(parameters: &str) -> Result<&str, String> {
        debug_assert!(parameters.starts_with('('));
        let mut quote = None;
        let mut paren_depth = 0usize;
        let mut brace_depth = 0usize;

        for (index, character) in parameters.char_indices() {
            if let Some(delimiter) = quote {
                if character == delimiter {
                    quote = None;
                }
                continue;
            }
            match character {
                '\'' | '"' => quote = Some(character),
                '{' => brace_depth += 1,
                '}' if brace_depth == 0 => {
                    return Err("Unexpected '}' in .model parameter list".to_owned());
                }
                '}' => brace_depth -= 1,
                '(' if brace_depth == 0 => paren_depth += 1,
                ')' if brace_depth == 0 => {
                    if paren_depth == 0 {
                        return Err("Unexpected ')' in .model parameter list".to_owned());
                    }
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        if !parameters[index + character.len_utf8()..].trim().is_empty() {
                            return Err(
                                "Unexpected content after the closing .model parameter list"
                                    .to_owned(),
                            );
                        }
                        return Ok(&parameters[1..index]);
                    }
                }
                _ => {}
            }
        }

        if quote.is_some() {
            Err("Unterminated quoted value in .model parameter list".to_owned())
        } else if brace_depth != 0 {
            Err("Unterminated braced value in .model parameter list".to_owned())
        } else {
            Err("Unterminated parenthesized .model parameter list".to_owned())
        }
    }

    /// Parse model assignments without losing quoted strings, braced
    /// expressions, nested function calls, or whitespace around `=`.
    fn parse_model_parameters(params_str: &str, model: &mut ParsedModel) -> Result<(), String> {
        let bytes = params_str.as_bytes();
        let mut index = 0usize;
        let mut declared = HashSet::new();

        while index < bytes.len() {
            while index < bytes.len()
                && (bytes[index].is_ascii_whitespace() || bytes[index] == b',')
            {
                index += 1;
            }
            if index == bytes.len() {
                break;
            }

            let key_start = index;
            while index < bytes.len()
                && !bytes[index].is_ascii_whitespace()
                && !matches!(bytes[index], b'=' | b',')
            {
                index += 1;
            }
            let key = &params_str[key_start..index];
            if key.is_empty()
                || !key.chars().enumerate().all(|(position, character)| {
                    (position > 0 && character.is_ascii_digit())
                        || character.is_ascii_alphabetic()
                        || matches!(character, '_' | '.' | '$')
                })
            {
                return Err(format!("Invalid .model parameter name '{key}'"));
            }
            let key_end = index;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index == bytes.len() || bytes[index] != b'=' {
                // A card may also write `NAME VALUE` (`BF 20`) or a bare
                // flag (`VDMOS(... pchan)`). A run's parser reads a number
                // after the name as its value and a lone name as 1, so the
                // library reads them the same way.
                let token_end = params_str[index..]
                    .find(|character: char| character.is_ascii_whitespace() || character == ',')
                    .map_or(params_str.len(), |offset| index + offset);
                let (value, next) = match Self::parse_spice_number(&params_str[index..token_end]) {
                    Ok(value) => (value, token_end),
                    Err(()) => (1.0, key_end),
                };
                let key = Self::declare_model_parameter(&mut declared, key)?;
                model.parameters.insert(key, value);
                index = next;
                continue;
            }
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index == bytes.len() || bytes[index] == b',' {
                return Err(format!(".model parameter '{key}' has an empty value"));
            }

            let value_start = index;
            let mut quote = None;
            let mut brace_depth = 0usize;
            let mut paren_depth = 0usize;
            while index < bytes.len() {
                let character = bytes[index];
                if let Some(delimiter) = quote {
                    if character == delimiter {
                        quote = None;
                    }
                    index += 1;
                    continue;
                }
                match character {
                    b'\'' | b'"' => quote = Some(character),
                    b'{' => brace_depth += 1,
                    b'}' if brace_depth == 0 => {
                        return Err(format!(
                            "Unexpected '}}' in value for .model parameter '{key}'"
                        ));
                    }
                    b'}' => brace_depth -= 1,
                    b'(' => paren_depth += 1,
                    b')' if paren_depth == 0 => {
                        return Err(format!(
                            "Unexpected ')' in value for .model parameter '{key}'"
                        ));
                    }
                    b')' => paren_depth -= 1,
                    b',' if brace_depth == 0 && paren_depth == 0 => break,
                    character
                        if character.is_ascii_whitespace()
                            && brace_depth == 0
                            && paren_depth == 0 =>
                    {
                        break;
                    }
                    _ => {}
                }
                index += 1;
            }
            if quote.is_some() {
                return Err(format!(
                    "Unterminated quoted value for .model parameter '{key}'"
                ));
            }
            if brace_depth != 0 {
                return Err(format!(
                    "Unterminated braced value for .model parameter '{key}'"
                ));
            }
            if paren_depth != 0 {
                return Err(format!(
                    "Unterminated parenthesized value for .model parameter '{key}'"
                ));
            }

            let value = params_str[value_start..index].trim();
            if value.is_empty() {
                return Err(format!(".model parameter '{key}' has an empty value"));
            }
            let key = Self::declare_model_parameter(&mut declared, key)?;
            if let Ok(value) = Self::parse_spice_number(value) {
                model.parameters.insert(key, value);
            } else {
                model
                    .string_params
                    .insert(key, Self::parse_model_string_value(value));
            }
        }
        Ok(())
    }

    /// A parameter's name in lower case, refused when the card already set
    /// it. `LEVEL` may repeat, and the last one wins.
    fn declare_model_parameter(
        declared: &mut HashSet<String>,
        key: &str,
    ) -> Result<String, String> {
        let key = key.to_ascii_lowercase();
        if key != "level" && !declared.insert(key.clone()) {
            return Err(format!(
                ".model parameter '{key}' is declared more than once (parameter names are case-insensitive)"
            ));
        }
        Ok(key)
    }

    /// One string-valued `.model` parameter: a quoted one without its quotes
    /// and otherwise as written, as the deck lexer reads it (a backslash in
    /// `file="C:\data\x.tbl"` is a separator), and an unquoted token as
    /// foundry libraries write it.
    fn parse_model_string_value(value: &str) -> String {
        value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .or_else(|| {
                value
                    .strip_prefix('\'')
                    .and_then(|value| value.strip_suffix('\''))
            })
            .unwrap_or(value)
            .to_owned()
    }

    /// Parse one `.lib` numeric value with the deck's own number grammar.
    ///
    /// A `.lib` body is ordinary SPICE: ngspice splices the referenced
    /// section into the deck (`expand_section_references` in `inpcom.c`) and
    /// evaluates its cards with the same `INPevaluate` as every other line,
    /// so there is no library number dialect to honour and this boundary must
    /// not invent one. It defers to the netlist lexer's parser and adds only
    /// the two rules its callers need on top:
    ///
    /// * The token must be consumed whole. Here a value that is not a number
    ///   is a *string* parameter, and the deck rule of ignoring trailing
    ///   letters after a valid suffix would read a model name such as
    ///   `2N2222` as `2e-9` rather than leaving it a string.
    /// * The result must be finite, so an overflowing literal stays a string
    ///   instead of becoming an infinite model parameter.
    fn parse_spice_number(s: &str) -> Result<f64, ()> {
        match parse_spice_value_complete(s) {
            Ok(value) if value.is_finite() => Ok(value),
            _ => Err(()),
        }
    }

    /// Build the final parse result
    fn build_result(&mut self) -> LibParseResult {
        self.resolved_source_paths.clear();
        self.resolved_dependency_targets.clear();
        LibParseResult {
            sections: std::mem::take(&mut self.sections),
            top_level_models: std::mem::take(&mut self.top_level_models),
            top_level_subcircuits: std::mem::take(&mut self.top_level_subcircuits),
            errors: std::mem::take(&mut self.errors),
            encrypted: std::mem::take(&mut self.encrypted),
            resolved_sources: std::mem::take(&mut self.resolved_sources),
            resolved_dependencies: std::mem::take(&mut self.resolved_dependencies),
        }
    }
}

//=============================================================================
// Parse Result
//=============================================================================

/// Result of parsing a .lib file
#[derive(Debug, Clone)]
pub struct LibParseResult {
    /// Named sections (corners)
    pub sections: Vec<LibSection>,
    /// Models defined at top level (outside any section)
    pub top_level_models: Vec<ParsedModel>,
    /// Subcircuits defined at top level
    pub top_level_subcircuits: Vec<ParsedSubcircuit>,
    /// Errors encountered during parsing
    pub errors: Vec<ParseError>,
    /// Encrypted definitions and blocks, refused by name and never read.
    pub encrypted: Vec<EncryptedDefinition>,
    /// Canonical paths and exact contents read for the root file and every
    /// transitive include. Entries are unique by canonical path.
    pub resolved_sources: Vec<ResolvedLibSource>,
    /// Authenticated canonical resolution edges for every include/library path
    /// literal encountered while capturing the closure.
    pub resolved_dependencies: Vec<ResolvedLibDependency>,
}

/// One exact source captured while resolving a library dependency closure.
#[derive(Clone)]
pub struct ResolvedLibSource {
    pub path: PathBuf,
    /// Exact bytes read from the source, before BOM/encoding decoding.
    pub bytes: Arc<[u8]>,
    /// Decoded text consumed by the parser.
    pub content: Arc<str>,
}

impl std::fmt::Debug for ResolvedLibSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResolvedLibSource")
            .field("path", &self.path)
            .field("byte_len", &self.bytes.len())
            .finish()
    }
}

/// One canonical dependency edge captured during library import.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ResolvedLibDependency {
    pub owner: PathBuf,
    pub requested_path: String,
    pub target: PathBuf,
}

impl LibParseResult {
    /// Check if parsing was successful (no errors)
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Get all section names
    pub fn section_names(&self) -> Vec<&str> {
        self.sections.iter().map(|s| s.name.as_str()).collect()
    }

    /// Get a section by name
    pub fn get_section(&self, name: &str) -> Option<&LibSection> {
        self.sections
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Find a model by name (searches all sections)
    pub fn find_model(&self, name: &str) -> Option<&ParsedModel> {
        // First check top-level
        if let Some(m) = self
            .top_level_models
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(name))
        {
            return Some(m);
        }
        // Then check all sections
        for section in &self.sections {
            if let Some(m) = section
                .models
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(name))
            {
                return Some(m);
            }
        }
        None
    }

    /// Get total model count
    pub fn model_count(&self) -> usize {
        self.top_level_models.len() + self.sections.iter().map(|s| s.models.len()).sum::<usize>()
    }

    /// Get total subcircuit count
    pub fn subcircuit_count(&self) -> usize {
        self.top_level_subcircuits.len()
            + self
                .sections
                .iter()
                .map(|s| s.subcircuits.len())
                .sum::<usize>()
    }
}

//=============================================================================
// Section Enumeration
//=============================================================================

/// One `.lib` section a library source declares, and what it holds.
///
/// Which sections a corner file offers is a different question from binding
/// one: a deck that writes `.lib "corners.lib" tt` has to name a section
/// before any model is loaded, so the answer has to come from the caller's
/// own bytes rather than from an engine that already resolved them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibSectionSummary {
    /// Section name exactly as the opening `.lib` card spells it.
    pub name: String,
    /// `.model` cards the section declares.
    pub model_count: usize,
    /// `.subckt` definitions the section declares.
    pub subcircuit_count: usize,
}

/// Enumerate, in declaration order, the sections a library source declares.
///
/// The bytes are read by [`LibParser`]'s own card reader, on their own: a
/// section left open at end of file is not declared, while one displaced by a
/// second `.lib` opener is. Nothing is
/// read from the host filesystem and no engine state is touched, which also
/// means an `.include` inside the source is not followed — the counts are what
/// this file declares, not what its closure declares.
#[must_use]
pub fn enumerate_lib_sections(source: &[u8]) -> Vec<LibSectionSummary> {
    let Ok(content) = crate::netlist::decode_source_bytes(source) else {
        return Vec::new();
    };
    // Only a one-argument `.lib` card opens a section, and most sources a
    // caller asks about are ordinary decks that contain none. Walking the
    // cards first keeps the full library parse for the files that have
    // something to report.
    if !content.lines().any(|line| {
        crate::netlist::parse_lib_directive(line).is_some_and(|(_, section)| section.is_none())
    }) {
        return Vec::new();
    }
    // The bytes are read on their own: no dependency is followed and no path
    // is ever handed to the filesystem.
    LibParser::read_single_source(None, &content)
        .sections
        .iter()
        .map(|section| LibSectionSummary {
            name: section.name.clone(),
            model_count: section.models.len(),
            subcircuit_count: section.subcircuits.len(),
        })
        .collect()
}

/// The parameters the model file at `path`, whose text is `content`, sets
/// with `.param` where a run reads them: at its top level and in its `.lib`
/// sections, each name once, in the order it is first set. A `.param` inside
/// a subcircuit is that subcircuit's own and is left out, as is an
/// encrypted block. An `.include` is not followed: the names are this
/// file's own.
#[must_use]
pub fn parameter_names(path: &Path, content: &str) -> Vec<String> {
    let (content, _) = excise_encrypted(content, Some(path));
    let Ok(adapted) = super::adapt_spectre_model_library(path, &content) else {
        return Vec::new();
    };
    // A comment or a blank line between a card and its continuations, as
    // GF180's design.ngspice has, does not end the card.
    let cards = join_continuations(
        adapted
            .lines()
            .enumerate()
            .filter(|(_, text)| {
                let text = text.trim_start();
                !text.is_empty() && !text.starts_with('*')
            })
            .map(|(index, text)| SourceLine {
                file: None,
                line: index + 1,
                text: text.to_owned(),
            }),
    );
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut depth = 0usize;
    for card in cards {
        let line = card.text.trim();
        if LibParser::directive_rest(line, ".subckt").is_some() {
            depth += 1;
            continue;
        }
        if LibParser::directive_rest(line, ".ends").is_some() {
            depth = depth.saturating_sub(1);
            continue;
        }
        if depth > 0 {
            continue;
        }
        let Some(rest) = LibParser::directive_rest(line, ".param") else {
            continue;
        };
        for (name, _) in LibParser::param_assignments(rest) {
            if seen.insert(name.to_ascii_lowercase()) {
                names.push(name);
            }
        }
    }
    names
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// A foundry's switches file sets its parameters on one `.param` card
    /// and its continuations, with comments and blank lines among them; a
    /// section sets more, one of them again; a subcircuit's own `.param` is
    /// not the file's.
    #[test]
    fn a_files_parameters_are_named_once_outside_its_subcircuits() {
        let text = "* statistical switches\n\
.param\n\
+  sw_stat_global = 1\n\
+  sw_stat_mismatch = 1\n\
**\n\
********* Default mc skew value *********\n\
\n\
+ mc_skew = 3 ; a comment\n\
.lib typical\n\
.param corner_vth = 0.1 MC_SKEW=2\n\
.endl typical\n\
.subckt cap a b\n\
.param local = 4\n\
c1 a b {local*1p}\n\
.ends cap\n";
        assert_eq!(
            parameter_names(Path::new("design.ngspice"), text),
            [
                "sw_stat_global",
                "sw_stat_mismatch",
                "mc_skew",
                "corner_vth"
            ]
        );
    }

    fn unique_lib_parser_temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rspice-lib-parser-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos()
        ))
    }

    #[test]
    fn parser_rejects_unclosed_lib_section() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(".lib TT\n.model nch NMOS (LEVEL=1)\n");

        assert!(
            !result.is_ok(),
            "missing .endl must be a parser error, not an implicit close"
        );
        assert!(
            result
                .errors
                .iter()
                .any(|error| error.message.contains("'TT'")
                    && error.message.to_ascii_lowercase().contains(".endl")),
            "errors should name the unterminated section: {:?}",
            result.errors
        );
    }

    /// LTspice's one-argument `.lib file.lib` includes the file whole, and
    /// QSPICE and LTspice model files annotate parameters after a `;`.
    #[test]
    fn a_one_argument_lib_file_is_included_and_a_semicolon_ends_a_card() {
        let dir = unique_lib_parser_temp_dir("lib-file-include");
        std::fs::create_dir_all(&dir).expect("fixture directory");
        std::fs::write(
            dir.join("inner.lib"),
            ".subckt BUF in out\nE1 out 0 in 0 1\n.ends BUF\n",
        )
        .expect("inner library");
        let outer = dir.join("outer.lib");
        std::fs::write(
            &outer,
            "* vendor library\n\
             .lib inner.lib\n\
             .model QA NPN(BF=100 ; forward beta\n\
             + VAF=50) ; Early voltage\n",
        )
        .expect("outer library");

        let mut parser = LibParser::new(&dir);
        let result = parser.parse_file(&outer).expect("outer library reads");
        std::fs::remove_dir_all(&dir).ok();

        assert!(result.is_ok(), "{:?}", result.errors);
        assert!(result.sections.is_empty(), "no section is opened");
        assert!(
            result
                .top_level_subcircuits
                .iter()
                .any(|subcircuit| subcircuit.name.eq_ignore_ascii_case("BUF"))
        );
        let model = result
            .top_level_models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case("QA"))
            .expect("the commented model card imports");
        assert_eq!(model.parameters.get("bf").copied(), Some(100.0));
        assert_eq!(model.parameters.get("vaf").copied(), Some(50.0));
    }

    /// A card is described by the whole comment paragraph above it, not by the
    /// paragraph's last line, and a paragraph a blank line away belongs to
    /// nothing below it.
    #[test]
    fn a_card_is_described_by_its_whole_comment_paragraph() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            "* Library header.\n\
             \n\
             * ======\n\
             * Generic self-heating NPN (native VBIC).\n\
             * RTH is the one parameter a thermal placement needs.\n\
             .model QTH NPN (LEVEL=4 RTH=50)\n\
             .model QPLAIN NPN (BF=100)\n",
        );
        let description = |name: &str| {
            result
                .top_level_models
                .iter()
                .find(|model| model.name == name)
                .expect("parsed card")
                .description
                .clone()
        };

        assert_eq!(
            description("QTH").as_deref(),
            Some(
                "Generic self-heating NPN (native VBIC). \
                 RTH is the one parameter a thermal placement needs."
            )
        );
        assert_eq!(description("QPLAIN"), None);
    }

    /// A three-corner library shaped like a foundry corner file: one section
    /// per corner, models and a subcircuit inside them, and a `.include` the
    /// enumeration must not follow.
    const THREE_CORNER_LIBRARY: &str = "* demo180 corners\n\
         .include \"absent/shared_params.spi\"\n\
         .lib tt\n\
         .model nch NMOS (LEVEL=1 VTO=0.5)\n\
         .model pch PMOS (LEVEL=1 VTO=-0.5)\n\
         .subckt inv a y vdd vss\n\
         m1 y a vss vss nch\n\
         .ends inv\n\
         .endl tt\n\
         .lib ff\n\
         .model nch NMOS (LEVEL=1 VTO=0.4)\n\
         .endl ff\n\
         .lib ss\n\
         .model nch NMOS (LEVEL=1 VTO=0.6)\n\
         .model pch PMOS (LEVEL=1 VTO=-0.6)\n\
         .model dio D (IS=1e-15)\n\
         .endl ss\n";

    #[test]
    fn section_enumeration_reports_every_corner_with_its_own_counts() {
        let sections = enumerate_lib_sections(THREE_CORNER_LIBRARY.as_bytes());

        assert_eq!(
            sections,
            vec![
                LibSectionSummary {
                    name: "tt".to_owned(),
                    model_count: 2,
                    subcircuit_count: 1,
                },
                LibSectionSummary {
                    name: "ff".to_owned(),
                    model_count: 1,
                    subcircuit_count: 0,
                },
                LibSectionSummary {
                    name: "ss".to_owned(),
                    model_count: 3,
                    subcircuit_count: 0,
                },
            ],
            "sections must be reported in declaration order with the counts \
             each one declares"
        );
    }

    #[test]
    fn section_enumeration_never_reads_the_host_filesystem() {
        // The `.include` above names a path that does not exist. Enumeration
        // that consulted the host would fail differently depending on the
        // working directory; this one cannot.
        let sections = enumerate_lib_sections(THREE_CORNER_LIBRARY.as_bytes());
        assert_eq!(sections.len(), 3, "{sections:?}");

        let absolute = enumerate_lib_sections(
            ".lib tt\n.include \"/nonexistent/root.lib\"\n.model nch NMOS (LEVEL=1)\n.endl tt\n"
                .as_bytes(),
        );
        assert_eq!(
            absolute,
            vec![LibSectionSummary {
                name: "tt".to_owned(),
                model_count: 1,
                subcircuit_count: 0,
            }],
            "an unresolvable include is a dependency, not a reason to report \
             no sections"
        );
    }

    #[test]
    fn section_enumeration_matches_the_parser_on_malformed_endl() {
        // A section left open at end of file is a parse error and is not
        // declared; one displaced by a second opener is pushed with its error.
        // Enumeration must agree with the parser rather than close sections
        // the loader would refuse.
        let unclosed = ".lib tt\n.model nch NMOS (LEVEL=1)\n";
        assert!(
            !LibParser::new(".").parse_string(unclosed).is_ok(),
            "fixture must be the parser's unclosed-section case"
        );
        assert!(
            enumerate_lib_sections(unclosed.as_bytes()).is_empty(),
            "an unclosed final section is not a section the deck can select"
        );

        let displaced =
            ".lib tt\n.model nch NMOS (LEVEL=1)\n.lib ff\n.model nch NMOS (LEVEL=1)\n.endl ff\n";
        assert_eq!(
            enumerate_lib_sections(displaced.as_bytes()),
            vec![
                LibSectionSummary {
                    name: "tt".to_owned(),
                    model_count: 1,
                    subcircuit_count: 0,
                },
                LibSectionSummary {
                    name: "ff".to_owned(),
                    model_count: 1,
                    subcircuit_count: 0,
                },
            ],
            "a section displaced by a second .lib opener is still declared"
        );

        // A stray `.endl` closes nothing, exactly as it does in the parser.
        assert!(
            enumerate_lib_sections(".endl tt\n.model nch NMOS (LEVEL=1)\n".as_bytes()).is_empty()
        );
    }

    #[test]
    fn section_enumeration_reports_nothing_for_a_deck_without_sections() {
        assert!(
            enumerate_lib_sections(
                "* ordinary include\n.model nch NMOS (LEVEL=1)\n.subckt inv a y\n.ends inv\n"
                    .as_bytes()
            )
            .is_empty(),
            "a source with no .lib opener declares no sections"
        );
        assert!(
            enumerate_lib_sections(".lib \"corners.lib\" tt\n".as_bytes()).is_empty(),
            "a two-argument .lib card selects a section, it does not open one"
        );
        assert!(enumerate_lib_sections(&[]).is_empty());
    }

    #[test]
    fn parser_rejects_unclosed_subcircuit() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(".subckt amp in out\nr1 in out 1k\n");

        assert!(
            !result.is_ok(),
            "missing .ends must be a parser error, not dropped subcircuit content"
        );
        assert!(
            result
                .errors
                .iter()
                .any(|error| error.message.contains(".subckt amp")
                    && error.message.to_ascii_lowercase().contains(".ends")),
            "errors should name the unterminated subcircuit: {:?}",
            result.errors
        );
    }

    /// A subcircuit defined inside another is part of its text: the outer
    /// one is what the file defines, with its own parameters alone. One a
    /// section leaves open is named, and takes nothing of the next section.
    #[test]
    fn a_subcircuit_defined_inside_another_is_part_of_it() {
        let mut parser = LibParser::new(".");
        let regulator = ".SUBCKT REG IN OUT EN\n.param drop=0.2\n.SUBCKT REG_EN A B\n\
                         .param gain=5\nR1 A B 1k\n.ENDS REG_EN\nX1 EN OUT REG_EN\n.ENDS REG";
        let result = parser.parse_string(&format!("{regulator}\n.subckt HALF A B\n.ends HALF\n"));
        assert!(result.is_ok(), "{:?}", result.errors);
        let names = |subcircuits: &[ParsedSubcircuit]| {
            subcircuits
                .iter()
                .map(|subcircuit| subcircuit.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&result.top_level_subcircuits), ["REG", "HALF"]);
        let outer = &result.top_level_subcircuits[0];
        assert_eq!(outer.content, regulator);
        assert_eq!(outer.pins, ["IN", "OUT", "EN"]);
        assert_eq!(
            outer.parameter_defaults.keys().collect::<Vec<_>>(),
            ["drop"]
        );

        let result = parser.parse_string(
            ".lib tt\n.subckt LEFT A B\nR1 A B 1k\n.endl tt\n.lib ff\n.subckt AMP A B\n\
             R1 A B 1k\n.ends AMP\n.endl ff\n",
        );
        assert_eq!(
            result
                .errors
                .iter()
                .map(|error| error.definition.as_deref())
                .collect::<Vec<_>>(),
            [Some("LEFT")],
        );
        assert_eq!(names(&result.sections[1].subcircuits), ["AMP"]);
    }

    /// A library in which one subcircuit has lost its `.ends` keeps every
    /// other. Two that follow each other are each named, and their loose
    /// cards define nothing for the file.
    #[test]
    fn a_subcircuit_never_closed_costs_the_library_no_other() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".subckt FIRST A B\nR1 A B 1k\n.ends FIRST\n.subckt LOST A B\n.model DX D (IS=1n)\n\
             .subckt GONE A B\n.model DY D (IS=1n)\n.subckt OUTER A B\n.subckt INNER A B\n\
             .ends INNER\nX1 A B INNER\n.ends OUTER\n.model DZ D (IS=1n)\n.subckt LAST A B\n\
             R1 A B 1k\n.ends LAST\n",
        );
        assert_eq!(
            result
                .errors
                .iter()
                .map(|error| (error.definition.as_deref(), error.line))
                .collect::<Vec<_>>(),
            [(Some("LOST"), Some(4)), (Some("GONE"), Some(6))],
        );
        assert_eq!(
            result
                .top_level_subcircuits
                .iter()
                .map(|subcircuit| (subcircuit.name.as_str(), subcircuit.content.lines().count()))
                .collect::<Vec<_>>(),
            [("FIRST", 3), ("OUTER", 5), ("LAST", 3)],
        );
        assert_eq!(
            result
                .top_level_models
                .iter()
                .map(|model| model.name.as_str())
                .collect::<Vec<_>>(),
            ["DZ"],
        );
    }

    #[test]
    fn a_subcircuit_declaring_no_parameters_takes_its_bodys_plain_defaults() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".subckt nfet d g s b\n\
             +\n\
             .param l = 1 w = 1 nf = 1.0 mult = 1\n\
             .param leff = {l-0.02}\n\
             m1 d g s b nfet__model l={leff} w={w} nf={nf}\n\
             .ends nfet\n\
             .subckt declared d g s b w=2u\n\
             .param l = 1\n\
             m1 d g s b nmos w={w} l={l}\n\
             .ends declared\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let defaults = |name: &str| {
            let subcircuit = result
                .top_level_subcircuits
                .iter()
                .find(|subcircuit| subcircuit.name == name)
                .expect("the subcircuit");
            let mut defaults = subcircuit
                .parameter_defaults
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Vec<_>>();
            defaults.sort();
            defaults
        };
        let pairs = |list: &[(&str, &str)]| {
            list.iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            defaults("nfet"),
            pairs(&[("l", "1"), ("mult", "1"), ("nf", "1.0"), ("w", "1")]),
            "the worked-out leff is no parameter"
        );
        assert_eq!(defaults("declared"), pairs(&[("w", "2u")]));
    }

    #[test]
    fn subcircuit_interface_preserves_ports_defaults_and_physical_source_line() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            "* interface contract\n\
             \n\
             .SuBcKt precision_amp inp inn out vdd vss params: GAIN=100\n\
             + MODE=\"low noise\" SCALE={GAIN * 2} OFFSET = 2m\n\
             e1 out 0 inp inn {GAIN}\n\
             .ends precision_amp\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let subcircuit = result
            .top_level_subcircuits
            .first()
            .expect("one top-level subcircuit");
        assert_eq!(subcircuit.name, "precision_amp");
        assert_eq!(
            subcircuit.pins,
            ["inp", "inn", "out", "vdd", "vss"],
            "PARAMS: and defaults must never become terminals"
        );
        assert_eq!(
            subcircuit
                .parameter_defaults
                .get("GAIN")
                .map(String::as_str),
            Some("100")
        );
        assert_eq!(
            subcircuit
                .parameter_defaults
                .get("MODE")
                .map(String::as_str),
            Some("\"low noise\"")
        );
        assert_eq!(
            subcircuit
                .parameter_defaults
                .get("SCALE")
                .map(String::as_str),
            Some("{GAIN * 2}")
        );
        assert_eq!(
            subcircuit
                .parameter_defaults
                .get("OFFSET")
                .map(String::as_str),
            Some("2m")
        );
        assert_eq!(subcircuit.parameters.get("GAIN").copied(), Some(100.0));
        assert_eq!(
            subcircuit
                .parameters
                .get("OFFSET")
                .map(|value| value.to_bits()),
            Some((2e-3_f64).to_bits())
        );
        assert_eq!(subcircuit.source_line, Some(3));
    }

    #[test]
    fn parenthesized_subcircuit_interface_preserves_parameter_expressions() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".SuBcKt precision_filter (input, output, reference) OPTIONAL: substrate=0\n\
             + PARAMS: CURVE=lookup(1, 2) SCALE={pow(GAIN, 2)}\n\
             r1 input output 1k\n\
             .ends precision_filter\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let subcircuit = result
            .top_level_subcircuits
            .first()
            .expect("one top-level subcircuit");
        assert_eq!(subcircuit.name, "precision_filter");
        assert_eq!(subcircuit.pins, ["input", "output", "reference"]);
        assert_eq!(
            subcircuit
                .parameter_defaults
                .get("CURVE")
                .map(String::as_str),
            Some("lookup(1, 2)")
        );
        assert_eq!(
            subcircuit
                .parameter_defaults
                .get("SCALE")
                .map(String::as_str),
            Some("{pow(GAIN, 2)}")
        );
        assert!(
            !subcircuit.parameter_defaults.contains_key("substrate"),
            "OPTIONAL terminal defaults are not ordinary subcircuit parameters"
        );
        assert!(!subcircuit.parameters.contains_key("substrate"));
        assert_eq!(
            subcircuit.optional_pins,
            [("substrate".to_string(), "0".to_string())]
        );
    }

    #[test]
    fn a_pspice_part_lists_its_optional_pins_with_their_default_nodes() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".subckt 7404 A Y\n\
             + optional: DPWR=$G_DPWR DGND = $G_DGND\n\
             + params: MNTYMXDLY=0\n\
             U1 inv DPWR DGND A Y D0_GATE IO_STD MNTYMXDLY={MNTYMXDLY}\n\
             .ends 7404\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let part = result.top_level_subcircuits.first().expect("one part");
        assert_eq!(part.pins, ["A", "Y"]);
        assert_eq!(
            part.optional_pins,
            [
                ("DPWR".to_string(), "$G_DPWR".to_string()),
                ("DGND".to_string(), "$G_DGND".to_string()),
            ]
        );
        assert_eq!(
            part.parameter_defaults.get("MNTYMXDLY").map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn an_optional_pin_without_a_default_node_is_reported() {
        let mut parser = LibParser::new(".");
        let result =
            parser.parse_string(".subckt 7404 A Y optional: DPWR DGND=$G_DGND\n.ends 7404\n");

        assert!(
            result.errors.iter().any(|error| format!("{error:?}")
                .contains("takes <port>=<default node> pairs, but found 'DPWR'")),
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn a_continued_parenthesized_port_list_is_the_whole_interface() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(".SuBcKt resistor\n+ (1 2)\nr1 1 2 1k\n.eNdS resistor\n");

        assert!(result.is_ok(), "{:?}", result.errors);
        let subcircuit = result
            .top_level_subcircuits
            .first()
            .expect("one top-level subcircuit");
        assert_eq!(subcircuit.name, "resistor");
        assert_eq!(subcircuit.pins, ["1", "2"]);
    }

    #[test]
    fn subcircuit_names_retain_internal_parentheses() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".subckt S861(C1)_5000/SIE input output\n\
             .ends S861(C1)_5000/SIE\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let subcircuit = result
            .top_level_subcircuits
            .first()
            .expect("one top-level subcircuit");
        assert_eq!(subcircuit.name, "S861(C1)_5000/SIE");
        assert_eq!(subcircuit.pins, ["input", "output"]);
    }

    #[test]
    fn subckt_prefix_lookalike_is_not_a_declaration() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".SUBCKTfoo vendor extension\n\
             .model visible D\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        assert!(result.top_level_subcircuits.is_empty());
        assert!(result.find_model("visible").is_some());
    }

    #[test]
    fn plain_subcircuit_interfaces_stop_at_optional_params_and_bare_assignments() {
        for source in [
            ".subckt optional input output OPTIONAL: reference=0 PARAMS: GAIN=(1+2)\n\
             .ends optional\n",
            ".subckt bare input output GAIN=(1+2)\n.ends bare\n",
            ".subckt param input output PARAM GAIN=(1+2)\n.ends param\n",
            ".subckt param_colon input output PARAM: GAIN=(1+2)\n.ends param_colon\n",
            ".subckt parameters input output PARAMETERS GAIN=(1+2)\n.ends parameters\n",
            ".subckt parameters_colon input output PARAMETERS: GAIN=(1+2)\n\
             .ends parameters_colon\n",
        ] {
            let mut parser = LibParser::new(".");
            let result = parser.parse_string(source);
            assert!(result.is_ok(), "{source:?}: {:?}", result.errors);
            let subcircuit = result
                .top_level_subcircuits
                .first()
                .expect("one top-level subcircuit");
            assert_eq!(subcircuit.pins, ["input", "output"]);
            assert_eq!(
                subcircuit
                    .parameter_defaults
                    .get("GAIN")
                    .map(String::as_str),
                Some("(1+2)")
            );
            assert!(!subcircuit.parameter_defaults.contains_key("reference"));
            assert!(!subcircuit.parameters.contains_key("reference"));
        }
    }

    #[test]
    fn malformed_parenthesized_subcircuit_interfaces_are_diagnostic() {
        for (source, expected) in [
            (
                ".subckt empty ()\n.ends empty\n",
                "formal-port list cannot be empty",
            ),
            (
                ".subckt nested ((input output))\n.ends nested\n",
                "nested parentheses",
            ),
            (
                ".subckt unclosed (input output\n.ends unclosed\n",
                "missing its closing ')'",
            ),
            (
                ".subckt trailing (input output) reference\n.ends trailing\n",
                "only OPTIONAL or parameter declarations may follow",
            ),
            (
                ".subckt assigned (input GAIN=1)\n.ends assigned\n",
                "may contain only ports",
            ),
            (
                ".subckt adjacent(input output)\n.ends adjacent\n",
                "balanced outer pair",
            ),
        ] {
            let mut parser = LibParser::new(".");
            let result = parser.parse_string(source);
            assert!(!result.is_ok(), "{source:?} must fail");
            assert!(
                result
                    .errors
                    .iter()
                    .any(|error| { error.message.contains(expected) && error.line == Some(1) }),
                "{source:?} should report {expected:?}: {:?}",
                result.errors
            );
            assert!(
                result.top_level_subcircuits.is_empty(),
                "{source:?} must not publish a partial interface"
            );
        }
    }

    #[test]
    fn quoted_model_string_parameters_are_read_as_written() {
        // A quote runs to the next one with nothing escaped, as the deck
        // lexer reads it, so a Windows path keeps its separators, a trailing
        // one included.
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".model nch NMOS (LEVEL=1 VERSION_TAG=\"release\\candidate\" \
             FILE=\"C:\\lib\\nmos.tbl\" DIR=\"tables\\\")\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let model = result
            .top_level_models
            .first()
            .expect("one top-level model");
        for (name, value) in [
            ("version_tag", r"release\candidate"),
            ("file", r"C:\lib\nmos.tbl"),
            ("dir", r"tables\"),
        ] {
            assert_eq!(
                model.string_params.get(name).map(String::as_str),
                Some(value),
                "{name}"
            );
        }
    }

    /// GF180 heads each parameter group of its `pmos_6p0` card with a
    /// comment, and a blank line or a comment between a card and its
    /// continuations ends the card for no simulator; the comment above the
    /// next card still describes it.
    #[test]
    fn comments_and_blank_lines_inside_a_card_do_not_end_it() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".model pmos_6p0.0 pmos\n\
             ***** Flag Parameter ***\n\
             +level = 54                    version = 4.6\n\
             \n\
             ***** Process Parameter ***\n\
             +toxe = 1.56e-8 ; the oxide\n\
             \n\
             * a diode\n\
             .model dio d is=1e-14\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let pmos = &result.top_level_models[0];
        assert_eq!(pmos.level, Some(54));
        assert_eq!(pmos.parameters.get("toxe").copied(), Some(1.56e-8));
        assert_eq!(pmos.description, None);
        let diode = &result.top_level_models[1];
        assert_eq!(diode.description.as_deref(), Some("a diode"));
    }

    #[test]
    fn model_parser_preserves_grouped_values_spacing_and_physical_source_line() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            "\n\
             .MoDeL nch NMOS ( LEVEL = 54,\n\
             + VERSION_TAG = \"release candidate\" SCALE={GAIN * 2}\n\
             + TABLE=lookup(1, 2) OFFSET = 2m )\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let model = result
            .top_level_models
            .first()
            .expect("one top-level model");
        assert_eq!(model.level, Some(54));
        assert_eq!(model.parameters.get("offset").copied(), Some(2e-3));
        assert_eq!(
            model.string_params.get("version_tag").map(String::as_str),
            Some("release candidate")
        );
        assert_eq!(
            model.string_params.get("scale").map(String::as_str),
            Some("{GAIN * 2}")
        );
        assert_eq!(
            model.string_params.get("table").map(String::as_str),
            Some("lookup(1, 2)")
        );
        assert_eq!(model.source_line, Some(2));
    }

    /// `.lib` numbers are deck numbers. A unit suffix and a scale after an
    /// exponent resolve the way they do on any other card, `mil` is the
    /// thousandth of an inch the deck parser reads, and a token the grammar
    /// cannot consume whole stays a string parameter rather than becoming the
    /// number its leading characters happen to spell.
    #[test]
    fn model_parameters_read_numbers_with_the_deck_grammar() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".model nch NMOS (LEVEL=1 CJ=10uF TOX=1mil GAIN=1e3k SCALE=1meg PART=2N2222 HUGE=1e400)
",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let model = result
            .top_level_models
            .first()
            .expect("one top-level model");

        // Each value is the double nearest the decimal the literal and its
        // scale spell together: `10u` is 10e-6, not the double nearest 10
        // times the double nearest 1e-6, which is a unit in the last place
        // below it.
        assert_eq!(model.parameters.get("cj").copied(), Some(10e-6));
        assert_eq!(model.parameters.get("tox").copied(), Some(25.4e-6));
        assert_eq!(model.parameters.get("gain").copied(), Some(1e6));
        assert_eq!(model.parameters.get("scale").copied(), Some(1e6));

        assert!(!model.parameters.contains_key("part"));
        assert_eq!(
            model.string_params.get("part").map(String::as_str),
            Some("2N2222")
        );
        assert!(!model.parameters.contains_key("huge"));
        assert_eq!(
            model.string_params.get("huge").map(String::as_str),
            Some("1e400")
        );
    }

    #[test]
    fn malformed_model_cards_are_diagnostic_and_never_partially_published() {
        for (source, expected) in [
            (".model\n", "missing its model name"),
            (".model nch\n", "missing its device model type"),
            (".model nch NMOS (A=)\n", "empty value"),
            (
                ".model nch NMOS (A=\"unterminated)\n",
                "Unterminated quoted",
            ),
            (".model nch NMOS (A={unterminated)\n", "Unterminated braced"),
            (
                ".model nch NMOS (A=lookup(1, 2)\n",
                "Unterminated parenthesized",
            ),
            (
                ".model nch NMOS (A=1) trailing\n",
                "Unexpected content after",
            ),
        ] {
            let mut parser = LibParser::new(".");
            let result = parser.parse_string(source);
            assert!(!result.is_ok(), "{source:?} must fail");
            assert!(
                result
                    .errors
                    .iter()
                    .any(|error| error.message.contains(expected) && error.line == Some(1)),
                "{source:?} should report {expected:?}: {:?}",
                result.errors
            );
            assert!(
                result.top_level_models.is_empty(),
                "{source:?} must not publish a partial model"
            );
        }
    }

    #[test]
    fn a_card_reads_bare_flags_and_name_value_pairs_as_a_run_does() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".model mp VDMOS(Rg=3 Vto=-2.5 pchan)\n.model q1 NPN(BF 20 IS 1e-14, RB=10 FLAG)\n",
        );
        assert!(result.is_ok(), "{:?}", result.errors);
        let model = |name: &str| {
            result
                .top_level_models
                .iter()
                .find(|model| model.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("{name} was read"))
        };
        let parameter = |name: &str, key: &str| {
            *model(name)
                .parameters
                .get(key)
                .unwrap_or_else(|| panic!("{name} has {key}"))
        };
        assert_eq!(parameter("mp", "pchan"), 1.0);
        assert_eq!(parameter("mp", "vto"), -2.5);
        assert_eq!(parameter("mp", "rg"), 3.0);
        assert_eq!(parameter("q1", "bf"), 20.0);
        assert!((parameter("q1", "is") - 1e-14).abs() < 1e-28);
        assert_eq!(parameter("q1", "rb"), 10.0);
        assert_eq!(parameter("q1", "flag"), 1.0);
    }

    #[test]
    fn model_parameter_and_model_names_are_unique_case_insensitively_per_scope() {
        let mut repeated_level_parser = LibParser::new(".");
        let repeated_level =
            repeated_level_parser.parse_string(".model model504 NPN (LEVEL=504 level=505)\n");
        assert!(repeated_level.is_ok(), "{:?}", repeated_level.errors);
        let repeated_level_model = repeated_level
            .top_level_models
            .first()
            .expect("one repeated-LEVEL model");
        assert_eq!(repeated_level_model.level, Some(505));
        assert_eq!(
            repeated_level_model.parameters.get("level").copied(),
            Some(505.0)
        );

        let mut duplicate_parameter_parser = LibParser::new(".");
        let duplicate_parameter =
            duplicate_parameter_parser.parse_string(".model nch NMOS (VTH0=0.4 vth0=0.5)\n");
        assert!(!duplicate_parameter.is_ok());
        assert!(duplicate_parameter.errors.iter().any(|error| {
            error
                .message
                .contains("declared more than once (parameter names are case-insensitive)")
        }));
        assert!(duplicate_parameter.top_level_models.is_empty());

        let mut duplicate_model_parser = LibParser::new(".");
        let duplicate_model = duplicate_model_parser.parse_string(
            ".model nch NMOS (LEVEL=1)\n\
             .model NCH NMOS (LEVEL=2)\n",
        );
        assert!(!duplicate_model.is_ok());
        assert_eq!(duplicate_model.top_level_models.len(), 1);
        assert!(duplicate_model.errors.iter().any(|error| {
            error.message.contains("Duplicate .model name 'NCH'") && error.line == Some(2)
        }));

        let mut separate_scopes_parser = LibParser::new(".");
        let separate_scopes = separate_scopes_parser.parse_string(
            ".lib TT\n\
             .model nch NMOS (LEVEL=1)\n\
             .endl TT\n\
             .lib FF\n\
             .model NCH NMOS (LEVEL=2)\n\
             .endl FF\n",
        );
        assert!(separate_scopes.is_ok(), "{:?}", separate_scopes.errors);
        assert_eq!(separate_scopes.sections.len(), 2);
    }

    #[test]
    fn model_directive_requires_a_complete_token_and_level_is_exact() {
        let mut lookalike_parser = LibParser::new(".");
        let lookalike = lookalike_parser.parse_string(".modelcheck nch NMOS (LEVEL=1)\n");
        assert!(lookalike.is_ok());
        assert!(lookalike.top_level_models.is_empty());

        for level in ["-1", "1.5", "4294967296", "NaN", "inf"] {
            let mut parser = LibParser::new(".");
            let result = parser.parse_string(&format!(".model nch NMOS (LEVEL={level})\n"));
            assert!(!result.is_ok(), "LEVEL={level} must fail");
            assert!(
                result
                    .errors
                    .iter()
                    .any(|error| error.message.contains("LEVEL must be"))
            );
            assert!(result.top_level_models.is_empty());
        }
    }

    /// IHP SG13G2's `sg13g2_moslv_parm.lib` writes its PSP 103 cards so; the
    /// level is the Verilog-A module's parameter, not a SPICE device level.
    #[test]
    fn a_verilog_a_models_card_keeps_a_fractional_level_as_its_modules_parameter() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(
            ".model sg13g2_lv_nmos_psp psp103va type = +1\n+ level = 103.60 tr = 27\n",
        );

        assert!(result.is_ok(), "{:?}", result.errors);
        let model = result.top_level_models.first().expect("the PSP 103 card");
        assert_eq!(model.level, None);
        assert_eq!(model.get_param("level"), Some(103.6));
    }

    #[test]
    fn parser_retains_unknown_spice_model_type_token_exactly() {
        let mut parser = LibParser::new(".");
        let result = parser.parse_string(".model power_fet VDMOS (LEVEL=1 KP=2e-3)\n");

        assert!(result.is_ok(), "custom model type must parse");
        let model = result
            .top_level_models
            .first()
            .expect("one top-level model");
        assert_eq!(model.model_type, ModelType::Other);
        assert_eq!(model.spice_type, "VDMOS");
    }

    fn write_depth_fixture(directory: &Path, source_count: usize) -> PathBuf {
        std::fs::create_dir_all(directory).expect("create depth fixture");
        for index in 0..source_count {
            let content = if index + 1 < source_count {
                format!(".incl \"{}.inc\"\n", index + 1)
            } else {
                ".model depth_n NMOS (LEVEL=1)\n".to_owned()
            };
            std::fs::write(directory.join(format!("{index}.inc")), content)
                .expect("write depth source");
        }
        directory.join("0.inc")
    }

    #[test]
    fn dependency_capture_matches_the_64_frame_execution_boundary() {
        let accepted_dir = unique_lib_parser_temp_dir("depth-accepted");
        let accepted_root =
            write_depth_fixture(&accepted_dir, crate::resource::DEFAULT_MAX_INCLUDE_DEPTH);
        let mut accepted_parser = LibParser::new(&accepted_dir);
        let accepted = accepted_parser
            .parse_file(&accepted_root)
            .expect("accepted depth fixture reads");
        assert!(accepted.is_ok(), "{:?}", accepted.errors);
        assert_eq!(
            accepted.resolved_sources.len(),
            crate::resource::DEFAULT_MAX_INCLUDE_DEPTH
        );
        assert_eq!(
            accepted.resolved_dependencies.len(),
            crate::resource::DEFAULT_MAX_INCLUDE_DEPTH - 1
        );

        let rejected_dir = unique_lib_parser_temp_dir("depth-rejected");
        let rejected_root = write_depth_fixture(
            &rejected_dir,
            crate::resource::DEFAULT_MAX_INCLUDE_DEPTH + 1,
        );
        let mut rejected_parser = LibParser::new(&rejected_dir);
        let rejected = rejected_parser
            .parse_file(&rejected_root)
            .expect("rejected depth fixture still reads its root");
        assert!(!rejected.is_ok());
        assert!(
            rejected
                .errors
                .iter()
                .any(|error| error.message.contains("include_depth")),
            "{:?}",
            rejected.errors
        );

        let _ = std::fs::remove_dir_all(accepted_dir);
        let _ = std::fs::remove_dir_all(rejected_dir);
    }

    #[test]
    fn discovery_treats_both_spice_separator_styles_consistently() {
        let directory = unique_lib_parser_temp_dir("mixed-separators");
        let subdirectory = directory.join("sub");
        std::fs::create_dir_all(&subdirectory).expect("create nested source directory");
        let dependency = subdirectory.join("device.inc");
        std::fs::write(&dependency, ".model nested_n NMOS (LEVEL=1)\n")
            .expect("write nested dependency");
        let root = directory.join("root.lib");
        std::fs::write(&root, ".include \"sub\\device.inc\"\n").expect("write backslash include");

        let mut parser = LibParser::new(&directory);
        let result = parser.parse_file(&root).expect("root source reads");

        assert!(result.is_ok(), "{:?}", result.errors);
        assert_eq!(result.resolved_dependencies.len(), 1);
        assert_eq!(
            result.resolved_dependencies[0].requested_path,
            "sub/device.inc"
        );
        assert_eq!(
            result.resolved_dependencies[0].target,
            std::fs::canonicalize(&dependency).expect("canonical dependency")
        );
        assert!(result.find_model("nested_n").is_some());

        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn conflicting_targets_for_one_normalized_edge_are_rejected() {
        let mut parser = LibParser::new(".");
        let owner = PathBuf::from("owner.lib");
        let first = PathBuf::from("first.inc");
        let second = PathBuf::from("second.inc");
        parser
            .record_resolved_dependency(owner.clone(), r"sub\device.inc", first.clone())
            .expect("first resolution is captured");

        let error = parser
            .record_resolved_dependency(owner, "sub/device.inc", second)
            .expect_err("normalized edge identity cannot silently change target");

        assert!(
            error.contains("Conflicting dependency resolution"),
            "{error}"
        );
        assert!(error.contains("sub/device.inc"), "{error}");
        assert_eq!(parser.resolved_dependencies.len(), 1);
        assert_eq!(parser.resolved_dependencies[0].target, first);
    }

    #[test]
    fn authenticated_closure_preserves_included_model_identity_without_filesystem_reads() {
        let root = PathBuf::from(r"C:\retained\root.lib");
        let included = PathBuf::from(r"C:\retained\models\device.inc");
        let mut parser = LibParser::new(r"C:\retained");
        let result = parser
            .parse_authenticated_closure(
                root.clone(),
                [
                    (root.clone(), b".include \"models/device.inc\"\n".to_vec()),
                    (
                        included.clone(),
                        b"* included card\n.model nested_n NMOS (LEVEL=1 KP=1e-3)\n".to_vec(),
                    ),
                ],
                [ResolvedLibDependency {
                    owner: root,
                    requested_path: "models/device.inc".to_owned(),
                    target: included.clone(),
                }],
            )
            .expect("sealed closure is structurally valid");

        assert!(result.is_ok(), "{:?}", result.errors);
        let model = result
            .find_model("nested_n")
            .expect("included model parses");
        assert_eq!(model.source_file.as_ref(), Some(&included));
        assert_eq!(model.source_line, Some(2));
        assert_eq!(result.resolved_sources.len(), 2);
        assert_eq!(result.resolved_dependencies.len(), 1);
    }

    #[test]
    fn authenticated_closure_never_falls_back_to_the_host_filesystem() {
        let root = PathBuf::from(r"C:\retained\root.lib");
        let included = PathBuf::from(r"C:\retained\device.inc");
        let mut parser = LibParser::new(r"C:\retained");
        let result = parser
            .parse_authenticated_closure(
                root.clone(),
                [(root, b".include \"device.inc\"\n".to_vec())],
                std::iter::empty(),
            )
            .expect("sealed closure is structurally valid");

        assert!(!result.is_ok());
        assert!(
            result.errors.iter().any(|error| error
                .message
                .contains("which is not among the files read with it")),
            "{:?}",
            result.errors
        );
        assert!(result.find_model("nested_n").is_none());
        assert!(!included.exists(), "test must not depend on a host file");
    }

    #[test]
    fn file_parser_bounds_root_and_transitive_source_bytes() {
        let directory = unique_lib_parser_temp_dir("source-byte-limits");
        std::fs::create_dir_all(&directory).expect("temporary directory is created");
        let included = directory.join("device.inc");
        std::fs::write(&included, ".model bounded_n NMOS (LEVEL=1)\n")
            .expect("included source is written");
        let root = directory.join("root.lib");
        std::fs::write(&root, ".include device.inc\n").expect("root library source is written");

        let root_limits = ResourceLimits::default().with(|limits| limits.max_netlist_bytes = 8);
        let root_error = LibParser::new(&directory)
            .with_resource_limits(root_limits)
            .parse_file(&root)
            .expect_err("oversized root source must fail before parsing");
        assert_eq!(root_error.kind(), io::ErrorKind::InvalidData);
        assert!(root_error.to_string().contains("netlist_bytes"));

        let root_bytes = std::fs::metadata(&root).expect("root metadata").len() as usize;
        let closure_limits = ResourceLimits::default()
            .with(|limits| limits.max_dependency_source_bytes = root_bytes);
        let result = LibParser::new(&directory)
            .with_resource_limits(closure_limits)
            .parse_file(&root)
            .expect("bounded root source itself reads");
        assert!(!result.is_ok());
        assert!(
            result
                .errors
                .iter()
                .any(|error| error.message.contains("dependency_source_bytes")),
            "{:?}",
            result.errors
        );
        assert!(result.find_model("bounded_n").is_none());

        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn file_parser_honors_abort() {
        use crate::abort_signal::{CountingAbort, ImmediateAbort};

        let directory = unique_lib_parser_temp_dir("abort");
        std::fs::create_dir_all(&directory).expect("temporary directory is created");
        std::fs::write(directory.join("one.inc"), ".model one NMOS (LEVEL=1)\n")
            .expect("first include source is written");
        std::fs::write(directory.join("two.inc"), ".model two NMOS (LEVEL=1)\n")
            .expect("second include source is written");
        let root = directory.join("root.lib");
        std::fs::write(&root, ".include one.inc\n.include two.inc\n")
            .expect("root library source is written");

        let abort_error = LibParser::new(&directory)
            .parse_file_with_abort(&root, &ImmediateAbort)
            .expect_err("immediate abort must fail closed");
        assert_eq!(abort_error.kind(), io::ErrorKind::Interrupted);

        let delayed_abort = CountingAbort::new(2);
        let abort_error = LibParser::new(&directory)
            .parse_file_with_abort(&root, &delayed_abort)
            .expect_err("bounded source reads must poll cancellation");
        assert_eq!(abort_error.kind(), io::ErrorKind::Interrupted);
        assert!(delayed_abort.count() >= 3);

        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn repeated_include_expansion_is_bounded_even_when_source_is_deduplicated() {
        let directory = unique_lib_parser_temp_dir("repeated-expansion-limit");
        std::fs::create_dir_all(&directory).expect("temporary directory is created");
        let included = directory.join("device.inc");
        std::fs::write(&included, ".model repeated_n NMOS (LEVEL=1)\n")
            .expect("included source is written");
        let root = directory.join("root.lib");
        std::fs::write(&root, ".include device.inc\n.include device.inc\n")
            .expect("root library source is written");

        let root_bytes = std::fs::metadata(&root).expect("root metadata").len() as usize;
        let include_bytes = std::fs::metadata(&included)
            .expect("include metadata")
            .len() as usize;
        let limit = 2 * include_bytes - 1;
        assert!(root_bytes <= limit && include_bytes <= limit);
        let limits =
            ResourceLimits::default().with(|limits| limits.max_expanded_source_bytes = limit);
        let result = LibParser::new(&directory)
            .with_resource_limits(limits)
            .parse_file(&root)
            .expect("individual sources read within their limits");

        assert!(!result.is_ok());
        assert_eq!(result.resolved_sources.len(), 2);
        assert!(
            result
                .errors
                .iter()
                .any(|error| error.message.contains("expanded_source_bytes")),
            "{:?}",
            result.errors
        );

        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn a_broken_definition_is_reported_by_name_and_its_neighbours_still_parse() {
        let source = ".model GOOD1 D (IS=1e-14)\n\
                      .model BROKEN D (IS=1e-14 N=1\n\
                      .subckt\n\
                      .model LEAKED D (IS=1e-15)\n\
                      .ends\n\
                      .subckt AMP IN OUT\n\
                      R1 IN OUT 1k\n\
                      .ends AMP\n\
                      .model GOOD2 NPN (BF=100)\n";
        let result = LibParser::new(".").parse_string(source);
        let models = result
            .top_level_models
            .iter()
            .map(|model| model.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(models, ["GOOD1", "GOOD2"], "{:?}", result.errors);
        assert_eq!(result.top_level_subcircuits.len(), 1);
        assert_eq!(result.top_level_subcircuits[0].name, "AMP");
        let refused = result
            .errors
            .iter()
            .map(|error| (error.definition.as_deref(), error.line))
            .collect::<Vec<_>>();
        assert_eq!(
            refused,
            [(Some("BROKEN"), Some(2)), (Some(".subckt"), Some(3))]
        );
    }

    #[test]
    fn an_encrypted_subcircuit_is_refused_and_never_parsed() {
        let source = ".subckt SEALED IN+ IN- V+ V- OUT\n.prot\n\
                      Zk3Qw8Ur1Ty6Op4As9Df2Gh7Jk5Lz0Xc\n.unprot\n.ends SEALED\n\
                      .model D1 D (IS=1e-14)\n";
        let result = LibParser::new(".").parse_string(source);
        assert!(result.is_ok(), "{:?}", result.errors);
        assert!(result.top_level_subcircuits.is_empty());
        assert_eq!(result.top_level_models.len(), 1);
        assert_eq!(result.encrypted.len(), 1);
        assert_eq!(result.encrypted[0].name.as_deref(), Some("SEALED"));
        assert_eq!(result.encrypted[0].line, 1);
    }

    fn write_library(label: &str, name: &str, text: &str) -> (PathBuf, PathBuf) {
        let directory = unique_lib_parser_temp_dir(label);
        std::fs::create_dir_all(&directory).expect("fixture directory");
        let root = directory.join(name);
        std::fs::write(&root, text).expect("library source");
        (directory, root)
    }

    fn section_model_names(result: &LibParseResult, section: &str) -> Vec<String> {
        let mut names = result
            .get_section(section)
            .unwrap_or_else(|| panic!("section {section} is listed: {:?}", result.section_names()))
            .models
            .iter()
            .map(|model| model.name.to_ascii_lowercase())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    /// A `.lib` naming another section of the same file is followed, as a run
    /// follows it: the section lists what it reaches, and each model names
    /// the line that defines it.
    #[test]
    fn a_section_lists_what_it_reaches_through_another_section_of_its_own_file() {
        let (directory, root) = write_library(
            "same-file-sections",
            "corners.lib",
            ".lib tt\n\
             .lib 'corners.lib' nmos_t\n\
             .model pch PMOS (LEVEL=1 VTO=-0.5)\n\
             .endl tt\n\
             .lib nmos_t\n\
             .model nch NMOS (LEVEL=1 VTO=0.5)\n\
             .endl nmos_t\n",
        );
        let result = LibParser::new(&directory)
            .parse_file(&root)
            .expect("library reads");
        std::fs::remove_dir_all(&directory).ok();

        assert!(result.is_ok(), "{:?}", result.errors);
        assert_eq!(result.section_names(), ["tt", "nmos_t"]);
        assert_eq!(section_model_names(&result, "tt"), ["nch", "pch"]);
        assert_eq!(section_model_names(&result, "nmos_t"), ["nch"]);
        let nch = result
            .get_section("tt")
            .and_then(|section| section.models.iter().find(|model| model.name == "nch"))
            .expect("tt reaches nch");
        assert_eq!(nch.source_line, Some(6));
        assert_eq!(result.resolved_sources.len(), 1, "one file is read");
        assert_eq!(result.resolved_dependencies.len(), 1);
        assert_eq!(
            result.resolved_dependencies[0].target,
            result.resolved_sources[0].path
        );
    }

    /// A section that reaches itself, directly or through another section,
    /// is circular; the sections that do not reach it still read.
    #[test]
    fn a_section_that_reaches_itself_is_circular() {
        let (directory, root) = write_library(
            "circular-section",
            "loop.lib",
            ".lib a\n\
             .lib 'loop.lib' b\n\
             .endl a\n\
             .lib b\n\
             .lib 'loop.lib' a\n\
             .endl b\n\
             .lib c\n\
             .model nch NMOS (LEVEL=1)\n\
             .endl c\n",
        );
        let result = LibParser::new(&directory)
            .parse_file(&root)
            .expect("library reads");
        std::fs::remove_dir_all(&directory).ok();

        assert!(!result.is_ok());
        let circular = result
            .errors
            .iter()
            .filter(|error| error.message.contains("Circular include/lib"))
            .count();
        assert_eq!(circular, 2, "{:?}", result.errors);
        assert!(
            result.errors.iter().all(|error| error.definition.is_none()),
            "a circular section concerns the file, not one definition"
        );
        assert_eq!(section_model_names(&result, "c"), ["nch"]);
    }

    /// An `.include` inside a section is read only with that section, and a
    /// section reads the file's top level too, which the top level lists.
    #[test]
    fn an_include_in_a_section_is_listed_under_that_section() {
        let (directory, root) = write_library(
            "section-include",
            "process.lib",
            ".model shared D (IS=1e-14)\n\
             .lib tt\n\
             .include 'tt_devices.inc'\n\
             .endl tt\n",
        );
        std::fs::write(
            directory.join("tt_devices.inc"),
            ".model nch NMOS (LEVEL=1)\n.subckt cell a b\nR1 a b 1k\n.ends cell\n",
        )
        .expect("included source");
        let result = LibParser::new(&directory)
            .parse_file(&root)
            .expect("library reads");
        std::fs::remove_dir_all(&directory).ok();

        assert!(result.is_ok(), "{:?}", result.errors);
        assert_eq!(
            result
                .top_level_models
                .iter()
                .map(|model| model.name.as_str())
                .collect::<Vec<_>>(),
            ["shared"]
        );
        assert_eq!(section_model_names(&result, "tt"), ["nch"]);
        let section = result.get_section("tt").expect("tt");
        assert_eq!(section.subcircuits.len(), 1);
        assert_eq!(
            section.subcircuits[0]
                .source_file
                .as_deref()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str()),
            Some("tt_devices.inc")
        );
        assert_eq!(result.resolved_sources.len(), 2);
    }

    /// The GlobalFoundries GF180MCU top file selects its device sections from
    /// its corner sections with `.lib 'sm141064.ngspice' <section>`; every
    /// section reads, and a corner lists the transistors it reaches.
    #[test]
    fn the_gf180_top_file_lists_its_sections() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/gf180mcu/models/sm141064.ngspice");
        let result = LibParser::new(".")
            .parse_file(&root)
            .expect("the GF180 top file reads");

        let file_errors = result
            .errors
            .iter()
            .filter(|error| error.definition.is_none())
            .collect::<Vec<_>>();
        assert!(file_errors.is_empty(), "{file_errors:?}");
        let sections = result.section_names();
        for corner in [
            "typical",
            "ff",
            "ss",
            "fs",
            "sf",
            "statistical",
            "bjt_typical",
            "diode_typical",
            "res_typical",
            "mimcap_typical",
            "moscap_typical",
            "nmos_3p3_t",
            "pmos_3p3_t",
        ] {
            assert!(sections.contains(&corner), "{corner} in {sections:?}");
        }
        let typical = section_model_names(&result, "typical");
        assert!(
            typical.iter().any(|name| name.starts_with("nmos_3p3"))
                && typical.iter().any(|name| name.starts_with("pmos_3p3")),
            "typical reaches the 3.3 V transistors: {typical:?}"
        );
        let nmos = result.get_section("nmos_3p3_t").expect("nmos_3p3_t");
        assert!(
            nmos.models
                .iter()
                .all(|model| typical.contains(&model.name.to_ascii_lowercase())),
            "typical lists every model of the section it selects"
        );
        assert_eq!(result.resolved_sources.len(), 1, "one file is read");
    }

    /// A Spectre `library` with `section`s lists its sections and what each
    /// reads, as a `.lib` file does.
    #[test]
    fn a_spectre_library_lists_its_sections() {
        let (directory, root) = write_library(
            "spectre-sections",
            "corners.scs",
            "simulator lang=spectre\n\
             library corners\n\
             section tt\n\
             model nch bsim4 type=n\n\
             endsection tt\n\
             section ff\n\
             model nch bsim4 type=n vth0=0.3\n\
             model pch bsim4 type=p\n\
             endsection ff\n\
             endlibrary corners\n",
        );
        let result = LibParser::new(&directory)
            .parse_file(&root)
            .expect("Spectre library reads");
        std::fs::remove_dir_all(&directory).ok();

        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let mut sections = result.section_names();
        sections.sort_unstable();
        assert_eq!(sections, ["ff", "tt"]);
        assert_eq!(section_model_names(&result, "tt"), ["nch"]);
        assert_eq!(section_model_names(&result, "ff"), ["nch", "pch"]);
    }
}
