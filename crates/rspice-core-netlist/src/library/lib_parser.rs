//! SPICE Library File Parser
//!
//! Advanced parser for foundry .lib files with support for:
//! - `.lib/.endl` section syntax (corners, process variants)
//! - `.include` directive handling
//! - Model parameter extraction and validation
//! - Corner selection (TT, FF, SS, SF, FS)
//!
//! # Format Overview
//! ```text
//! .lib TT
//! .model nmos nmos level=54 ...
//! .model pmos pmos level=54 ...
//! .endl TT
//!
//! .lib FF
//! .model nmos nmos level=54 ...
//! .endl FF
//! ```

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::encrypted::{EncryptedDefinition, excise_encrypted};
use super::manager::ModelType;
use crate::abort_signal::{AbortReader, AbortSignal, NoAbort};
use crate::netlist::lexer::parse_spice_value_complete;
use crate::resource::{
    ResourceKind, ResourceLimitError, ResourceLimits, ResourceReadError, read_bytes_limited,
};

/// Maximum distinct source files retained by one external library closure.
///
/// The byte and nesting budgets are configurable through [`ResourceLimits`].
/// This separate structural ceiling prevents tiny include fan-out attacks and
/// is intentionally far above normal foundry PDK closure sizes.
pub(crate) const DEFAULT_MAX_LIBRARY_SOURCE_FILES: usize = 16_384;

/// The message an interrupted library read carries; the only signal a caller
/// downstream of `io::Error` has that the failure was a cancellation.
const LIBRARY_READ_CANCELLED: &str = "library parsing aborted";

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
    /// Create a new parsed subcircuit
    pub fn new(name: impl Into<String>, pins: Vec<String>) -> Self {
        Self {
            name: name.into(),
            pins,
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

/// Parser for .lib format files
pub struct LibParser {
    /// Base directory for resolving .include paths
    base_dir: PathBuf,
    /// Top-level library directory used after the including file directory,
    /// matching the executable include processor's fallback order.
    root_dir: PathBuf,
    /// Current file being parsed
    current_file: Option<PathBuf>,
    /// Include depth (to prevent infinite recursion)
    include_depth: usize,
    /// Maximum include depth
    max_include_depth: usize,
    /// Configurable byte and include-depth policy for external sources.
    resource_limits: ResourceLimits,
    /// Aggregate exact source bytes retained by this parse.
    retained_source_bytes: usize,
    /// Aggregate bytes expanded through repeated SPICE dependencies.
    expanded_source_bytes: usize,
    /// Maximum distinct source files retained by this parse.
    max_source_files: usize,
    /// Canonical source stack used for deterministic cycle detection.
    include_stack: Vec<PathBuf>,
    /// Exact UTF-8 contents read during this parse, keyed by canonical path.
    resolved_sources: Vec<ResolvedLibSource>,
    resolved_source_paths: HashSet<PathBuf>,
    /// Canonical include-resolution decisions captured while filesystem
    /// semantics (symlinks, case rules, and search precedence) are available.
    resolved_dependencies: Vec<ResolvedLibDependency>,
    resolved_dependency_targets: HashMap<(PathBuf, String), PathBuf>,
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
    /// Optional authenticated source resolver. When populated, include
    /// traversal is satisfied exclusively from these retained bytes and exact
    /// owner/literal edges; the host filesystem is never consulted.
    authenticated_sources: Option<HashMap<PathBuf, Arc<[u8]>>>,
    authenticated_dependencies: Option<HashMap<(PathBuf, String), PathBuf>>,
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
                write!(f, "{}:{}: {}", file.display(), line, self.message)
            }
            (Some(file), None) => write!(f, "{}: {}", file.display(), self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

impl LibParser {
    /// Create a new parser with the given base directory
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        let base_dir = base_dir.into();
        Self {
            root_dir: base_dir.clone(),
            base_dir,
            current_file: None,
            include_depth: 0,
            max_include_depth: crate::resource::DEFAULT_MAX_INCLUDE_DEPTH,
            resource_limits: ResourceLimits::default(),
            retained_source_bytes: 0,
            expanded_source_bytes: 0,
            max_source_files: DEFAULT_MAX_LIBRARY_SOURCE_FILES,
            include_stack: Vec::new(),
            resolved_sources: Vec::new(),
            resolved_source_paths: HashSet::new(),
            resolved_dependencies: Vec::new(),
            resolved_dependency_targets: HashMap::new(),
            sections: Vec::new(),
            top_level_models: Vec::new(),
            top_level_subcircuits: Vec::new(),
            errors: Vec::new(),
            encrypted: Vec::new(),
            authenticated_sources: None,
            authenticated_dependencies: None,
        }
    }

    /// Apply resource limits to subsequent file and authenticated-closure parses.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_resource_limits(mut self, limits: ResourceLimits) -> Self {
        self.resource_limits = limits;
        self.max_include_depth = limits.max_include_depth;
        self
    }

    /// Override the distinct-source ceiling for subsequent parses.
    ///
    /// Production parses take the ceiling [`LibParser::new`] installs; this
    /// exists so the tests below can drive the cap down far enough to observe
    /// it refuse a fan-out without authoring 16,384 files.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_max_source_files(mut self, max_source_files: usize) -> Self {
        self.max_source_files = max_source_files;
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
    pub(crate) fn parse_file_with_abort(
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
        let content = crate::netlist::decode_source_bytes(&bytes)?;

        self.current_file = Some(path.clone());
        self.base_dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        self.root_dir = self.base_dir.clone();
        // The root library occupies the first include frame when it is
        // materialized from a generated deck. Starting at one keeps closure
        // discovery's exact boundary aligned with IncludeProcessor.
        self.include_depth = 1;
        self.include_stack.push(path.clone());
        self.record_resolved_source(path, &bytes, &content)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        self.record_expanded_source_bytes(bytes.len())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

        self.parse_source_content(&content, abort)?;
        self.include_stack.pop();

        Ok(self.build_result())
    }

    /// Parse library content from a string
    pub fn parse_string(&mut self, content: &str) -> LibParseResult {
        self.reset_parse_state();
        self.parse_source_content(content, &NoAbort)
            .expect("NoAbort cannot cancel string parsing");
        self.build_result()
    }

    /// Parse one source on its own. Every dependency it names is left
    /// unresolved, so nothing outside `content` is read, and every error and
    /// line number in the result is that source's own.
    pub(crate) fn parse_single_source(path: &Path, content: &str) -> LibParseResult {
        let mut parser = Self::new(path.parent().unwrap_or_else(|| Path::new("")));
        parser.current_file = Some(path.to_path_buf());
        parser.authenticated_sources = Some(HashMap::new());
        parser.authenticated_dependencies = Some(HashMap::new());
        parser
            .parse_source_content(content, &NoAbort)
            .expect("NoAbort cannot cancel string parsing");
        parser.build_result()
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
        let mut authenticated_sources = HashMap::new();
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
            if authenticated_sources.len() >= self.max_source_files {
                return Err(format!(
                    "authenticated library closure exceeds the {}-source file limit",
                    self.max_source_files
                ));
            }
            if authenticated_sources
                .insert(path.clone(), Arc::<[u8]>::from(bytes))
                .is_some()
            {
                return Err(format!(
                    "authenticated library closure repeats source '{}'",
                    path.display()
                ));
            }
        }
        let root_bytes = authenticated_sources.get(&root).cloned().ok_or_else(|| {
            format!(
                "authenticated library closure does not contain root '{}'",
                root.display()
            )
        })?;
        let mut authenticated_dependencies = HashMap::new();
        for dependency in dependencies {
            if !authenticated_sources.contains_key(&dependency.owner)
                || !authenticated_sources.contains_key(&dependency.target)
            {
                return Err(format!(
                    "authenticated dependency '{}' -> '{}' references a source outside the retained closure",
                    dependency.owner.display(),
                    dependency.target.display()
                ));
            }
            let requested_path =
                crate::netlist::normalize_source_path_literal(&dependency.requested_path)
                    .map_err(|error| error.to_string())?;
            let key = (dependency.owner.clone(), requested_path.clone());
            if let Some(existing) =
                authenticated_dependencies.insert(key, dependency.target.clone())
                && existing != dependency.target
            {
                return Err(format!(
                    "authenticated dependency '{}' in '{}' has conflicting targets '{}' and '{}'",
                    requested_path,
                    dependency.owner.display(),
                    existing.display(),
                    dependency.target.display()
                ));
            }
        }
        let content = crate::netlist::decode_source_bytes(&root_bytes)
            .map_err(|error| format!("authenticated root cannot be decoded: {error}"))?;
        self.authenticated_sources = Some(authenticated_sources);
        self.authenticated_dependencies = Some(authenticated_dependencies);
        self.current_file = Some(root.clone());
        self.base_dir = root.parent().unwrap_or(Path::new(".")).to_path_buf();
        self.root_dir = self.base_dir.clone();
        self.include_depth = 1;
        self.include_stack.push(root.clone());
        self.record_resolved_source(root, &root_bytes, &content)?;
        self.record_expanded_source_bytes(root_bytes.len())?;
        self.parse_source_content(&content, &NoAbort)
            .expect("NoAbort cannot cancel authenticated parsing");
        self.include_stack.pop();
        Ok(self.build_result())
    }

    fn reset_parse_state(&mut self) {
        self.current_file = None;
        self.include_depth = 0;
        self.retained_source_bytes = 0;
        self.expanded_source_bytes = 0;
        self.include_stack.clear();
        self.resolved_sources.clear();
        self.resolved_source_paths.clear();
        self.resolved_dependencies.clear();
        self.resolved_dependency_targets.clear();
        self.sections.clear();
        self.top_level_models.clear();
        self.top_level_subcircuits.clear();
        self.errors.clear();
        self.encrypted.clear();
        self.authenticated_sources = None;
        self.authenticated_dependencies = None;
    }

    fn record_resolved_source(
        &mut self,
        path: PathBuf,
        bytes: &[u8],
        content: &str,
    ) -> Result<(), String> {
        if self.resolved_source_paths.insert(path.clone()) {
            if self.resolved_sources.len() >= self.max_source_files {
                self.resolved_source_paths.remove(&path);
                return Err(format!(
                    "library closure exceeds the {}-source file limit",
                    self.max_source_files
                ));
            }
            let requested = self.retained_source_bytes.saturating_add(bytes.len());
            if let Err(error) = ResourceLimitError::ensure(
                ResourceKind::DependencySourceBytes,
                requested,
                self.resource_limits.max_dependency_source_bytes,
            ) {
                self.resolved_source_paths.remove(&path);
                return Err(error.to_string());
            }
            self.resolved_sources.push(ResolvedLibSource {
                path,
                bytes: Arc::from(bytes),
                content: Arc::from(content),
            });
            self.retained_source_bytes = requested;
        }
        Ok(())
    }

    fn record_expanded_source_bytes(&mut self, source_bytes: usize) -> Result<(), String> {
        let requested = self.expanded_source_bytes.saturating_add(source_bytes);
        ResourceLimitError::ensure(
            ResourceKind::ExpandedSourceBytes,
            requested,
            self.resource_limits.max_expanded_source_bytes,
        )
        .map_err(|error| error.to_string())?;
        self.expanded_source_bytes = requested;
        Ok(())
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
                    owner.display(),
                    existing.display(),
                    target.display()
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

    /// Internal parsing implementation
    fn parse_source_content(&mut self, content: &str, abort: &dyn AbortSignal) -> io::Result<()> {
        ensure_library_parse_not_aborted(abort)?;
        let source_path = self
            .current_file
            .as_deref()
            .unwrap_or_else(|| Path::new(""));
        let (content, encrypted) = excise_encrypted(content, self.current_file.as_deref());
        self.encrypted.extend(encrypted);
        match super::adapt_spectre_model_library(source_path, &content) {
            Ok(adapted) => self.parse_content(&adapted, abort)?,
            Err(error) => self.errors.push(ParseError {
                message: error.message,
                file: self.current_file.clone(),
                line: Some(error.line),
                definition: None,
            }),
        }
        Ok(())
    }

    /// Internal canonical SPICE parsing implementation.
    fn parse_content(&mut self, content: &str, abort: &dyn AbortSignal) -> io::Result<()> {
        let lines = self.preprocess_lines(content, abort)?;
        let mut current_section: Option<LibSection> = None;
        let mut current_section_start_line: Option<usize> = None;
        let mut subckt_content: Option<(ParsedSubcircuit, Vec<String>, usize)> = None;
        // A `.subckt` whose header failed: its body is skipped through
        // `.ends`, so none of its cards leak into the enclosing scope.
        let mut skipping_subckt = false;
        let mut last_comment = String::new();
        // The line the comment paragraph last grew on. A card's description is
        // the whole paragraph above it, so a comment on the very next line
        // joins the paragraph and one after a gap starts the next. Taking only
        // the paragraph's last line left a card described by the tail of a
        // sentence that began two lines up.
        let mut comment_line: Option<usize> = None;

        for (line_index, (line_number, line)) in lines.iter().enumerate() {
            if line_index.is_multiple_of(64) {
                ensure_library_parse_not_aborted(abort)?;
            }
            let line_number = *line_number;
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            // Track comments for descriptions
            if line.starts_with('*') {
                let comment = line.trim_start_matches('*').trim();
                if comment_line.is_none_or(|previous| previous + 1 != line_number) {
                    last_comment.clear();
                }
                if !comment.is_empty() && !comment.starts_with('=') {
                    if !last_comment.is_empty() {
                        last_comment.push(' ');
                    }
                    last_comment.push_str(comment);
                }
                comment_line = Some(line_number);
                continue;
            }

            let upper = line.to_uppercase();

            // A two-argument `.lib <file> <section>` is an external library
            // dependency; a one-argument `.lib <section>` opens an inline
            // section. Use the netlist parser's established tokenization so
            // quoted paths and directive boundaries stay consistent.
            if let Some((name_or_path, external_section)) =
                crate::netlist::parse_lib_directive(line)
            {
                if external_section.is_some() {
                    self.process_include(&name_or_path, line_number, abort)?;
                    last_comment.clear();
                    continue;
                }
                if let Some(section) = current_section.take() {
                    self.errors.push(ParseError {
                        message: format!(
                            ".lib {} at line {} is not closed by .endl before a new .lib section",
                            section.name,
                            current_section_start_line.unwrap_or(line_number)
                        ),
                        file: self.current_file.clone(),
                        line: current_section_start_line,
                        definition: None,
                    });
                    self.sections.push(section);
                }
                current_section = Some(LibSection::new(name_or_path));
                current_section_start_line = Some(line_number);
                last_comment.clear();
                continue;
            }

            // Handle .endl section end
            if upper.starts_with(".ENDL") {
                if let Some(section) = current_section.take() {
                    self.sections.push(section);
                    current_section_start_line = None;
                }
                continue;
            }

            // Handle .include
            if let Some(include_path) = crate::netlist::parse_include_directive(line) {
                self.process_include(&include_path, line_number, abort)?;
                continue;
            }

            // A Spectre `ahdl_include` lowers to `.veriloga`. It is an
            // authenticated source dependency, but its contents belong to the
            // Verilog-A compiler rather than the SPICE library parser.
            if let Some(include) = crate::netlist::parse_veriloga_source_directive(line) {
                self.process_veriloga_dependency(
                    &include.file_path.to_string_lossy(),
                    line_number,
                    abort,
                )?;
                continue;
            }

            // Handle .subckt start
            if Self::directive_rest(line, ".subckt").is_some() {
                match self.parse_subckt_start(line, line_number) {
                    Ok(mut subckt) => {
                        subckt.description = if last_comment.is_empty() {
                            None
                        } else {
                            Some(last_comment.clone())
                        };
                        subckt.source_file = self.current_file.clone();
                        subckt_content = Some((subckt, vec![line.to_string()], line_number));
                    }
                    Err(message) => {
                        self.errors.push(ParseError {
                            message,
                            file: self.current_file.clone(),
                            line: Some(line_number),
                            definition: Some(Self::definition_name(line)),
                        });
                        skipping_subckt = true;
                    }
                }
                last_comment.clear();
                continue;
            }

            // Handle .ends
            if upper.starts_with(".ENDS") {
                skipping_subckt = false;
                if let Some((mut subckt, mut content_lines, _)) = subckt_content.take() {
                    content_lines.push(line.to_string());
                    subckt.content = content_lines.join("\n");

                    if let Some(ref mut section) = current_section {
                        section.subcircuits.push(subckt);
                    } else {
                        self.top_level_subcircuits.push(subckt);
                    }
                }
                continue;
            }

            if skipping_subckt {
                continue;
            }

            // Inside subcircuit - collect content
            if let Some((_, ref mut content_lines, _)) = subckt_content {
                content_lines.push(line.to_string());
                continue;
            }

            // Handle .model. Match the complete directive token so a vendor
            // extension such as `.modelcheck` is not mistaken for a model.
            if Self::directive_rest(line, ".model").is_some() {
                match self.parse_model_line(line) {
                    Ok(mut model) => {
                        model.description = if last_comment.is_empty() {
                            None
                        } else {
                            Some(last_comment.clone())
                        };
                        model.source_file = self.current_file.clone();
                        model.source_line = Some(line_number);

                        let duplicate_line = if let Some(section) = current_section.as_ref() {
                            section
                                .models
                                .iter()
                                .find(|existing| existing.name.eq_ignore_ascii_case(&model.name))
                                .and_then(|existing| existing.source_line)
                        } else {
                            self.top_level_models
                                .iter()
                                .find(|existing| existing.name.eq_ignore_ascii_case(&model.name))
                                .and_then(|existing| existing.source_line)
                        };
                        if let Some(original_line) = duplicate_line {
                            self.errors.push(ParseError {
                                message: format!(
                                    "Duplicate .model name '{}' in the same scope (first declared at line {original_line})",
                                    model.name
                                ),
                                file: self.current_file.clone(),
                                line: Some(line_number),
                                definition: Some(model.name.clone()),
                            });
                        } else if let Some(ref mut section) = current_section {
                            section.models.push(model);
                        } else {
                            self.top_level_models.push(model);
                        }
                    }
                    Err(message) => self.errors.push(ParseError {
                        message,
                        file: self.current_file.clone(),
                        line: Some(line_number),
                        definition: Some(Self::definition_name(line)),
                    }),
                }
                last_comment.clear();
            }
        }

        if let Some((subckt, _, start_line)) = subckt_content {
            self.errors.push(ParseError {
                message: format!(
                    ".subckt {} at line {} is not closed by .ends",
                    subckt.name, start_line
                ),
                file: self.current_file.clone(),
                line: Some(start_line),
                definition: Some(subckt.name.clone()),
            });
        }

        if let Some(section) = current_section {
            let start_line = current_section_start_line;
            self.errors.push(ParseError {
                message: format!(
                    ".lib {} at line {} is not closed by .endl",
                    section.name,
                    start_line.unwrap_or(0)
                ),
                file: self.current_file.clone(),
                line: start_line,
                definition: None,
            });
        }
        Ok(())
    }

    /// Preprocess content: handle line continuations
    fn preprocess_lines(
        &self,
        content: &str,
        abort: &dyn AbortSignal,
    ) -> io::Result<Vec<(usize, String)>> {
        let mut result = Vec::new();
        let mut current_line = String::new();
        let mut current_line_number = 0;

        for (line_index, line) in content.lines().enumerate() {
            if line_index.is_multiple_of(64) {
                ensure_library_parse_not_aborted(abort)?;
            }
            // A card ends at an unquoted `;`, as it does for every simulator
            // that reads these files; QSPICE and LTspice model files annotate
            // their parameters that way.
            let trimmed = if line.trim_start().starts_with('*') {
                line.trim()
            } else {
                crate::netlist::strip_semicolon_comment(line).trim()
            };

            // Line continuation with +
            if trimmed.starts_with('+') {
                current_line.push(' ');
                current_line.push_str(trimmed.trim_start_matches('+').trim());
            } else {
                if !current_line.is_empty() {
                    result.push((current_line_number, std::mem::take(&mut current_line)));
                }
                current_line_number = line_index + 1;
                current_line = trimmed.to_string();
            }
        }

        if !current_line.is_empty() {
            result.push((current_line_number, current_line));
        }

        Ok(result)
    }

    /// Process an include directive
    fn process_include(
        &mut self,
        include_literal: &str,
        directive_line: usize,
        abort: &dyn AbortSignal,
    ) -> io::Result<()> {
        self.process_dependency(include_literal, directive_line, true, abort)
    }

    /// Retain a Verilog-A dependency without interpreting its contents as
    /// SPICE. The exact bytes and owner-relative resolution edge are still
    /// part of the authenticated closure.
    fn process_veriloga_dependency(
        &mut self,
        include_literal: &str,
        directive_line: usize,
        abort: &dyn AbortSignal,
    ) -> io::Result<()> {
        self.process_dependency(include_literal, directive_line, false, abort)
    }

    fn process_dependency(
        &mut self,
        include_literal: &str,
        directive_line: usize,
        parse_as_spice: bool,
        abort: &dyn AbortSignal,
    ) -> io::Result<()> {
        ensure_library_parse_not_aborted(abort)?;
        if self.authenticated_sources.is_some() {
            return self.process_authenticated_dependency(
                include_literal,
                directive_line,
                parse_as_spice,
                abort,
            );
        }
        if self.include_depth >= self.max_include_depth {
            self.errors.push(ParseError {
                message: format!(
                    "Maximum include depth ({}) exceeded",
                    self.max_include_depth
                ),
                file: self.current_file.clone(),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        }

        let include_path = crate::netlist::source_path_literal_to_host_path(include_literal);
        let candidates = if include_path.is_absolute() {
            vec![include_path.clone()]
        } else {
            let mut candidates = vec![
                self.base_dir.join(&include_path),
                self.root_dir.join(&include_path),
            ];
            for common in ["lib", "models", "../lib", "../models"] {
                candidates.push(self.base_dir.join(common).join(&include_path));
            }
            candidates
        };
        let mut last_error = None;
        let mut attempted_path = None;
        let canonical_path = candidates.into_iter().find_map(|candidate| {
            attempted_path.get_or_insert_with(|| candidate.clone());
            match std::fs::canonicalize(&candidate) {
                Ok(path) => Some(path),
                Err(error) => {
                    last_error = Some(error);
                    None
                }
            }
        });
        let canonical_path = match canonical_path {
            Some(path) => path,
            None => {
                let full_path = attempted_path.unwrap_or_else(|| include_path.clone());
                self.errors.push(ParseError {
                    message: format!(
                        "Include file not found: '{}' ({})",
                        full_path.display(),
                        last_error
                            .map(|error| error.to_string())
                            .unwrap_or_else(|| "no candidate path was produced".to_owned())
                    ),
                    file: self.current_file.clone(),
                    line: Some(directive_line),
                    definition: None,
                });
                return Ok(());
            }
        };
        if let Some(owner) = self.current_file.clone()
            && let Err(message) =
                self.record_resolved_dependency(owner, include_literal, canonical_path.clone())
        {
            self.errors.push(ParseError {
                message,
                file: self.current_file.clone(),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        }

        if self.include_stack.contains(&canonical_path) {
            let mut cycle = self
                .include_stack
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>();
            cycle.push(canonical_path.display().to_string());
            self.errors.push(ParseError {
                message: format!("Cyclic include dependency: {}", cycle.join(" -> ")),
                file: self.current_file.clone(),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        }

        if !self.resolved_source_paths.contains(&canonical_path)
            && self.resolved_sources.len() >= self.max_source_files
        {
            self.errors.push(ParseError {
                message: format!(
                    "library closure exceeds the {}-source file limit",
                    self.max_source_files
                ),
                file: self.current_file.clone(),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        }

        match read_library_file_bytes_limited(
            &canonical_path,
            ResourceKind::DependencySourceBytes,
            self.resource_limits.max_netlist_bytes,
            abort,
        ) {
            Ok(bytes) => match crate::netlist::decode_source_bytes(&bytes) {
                Ok(content) => {
                    if let Err(message) =
                        self.record_resolved_source(canonical_path.clone(), &bytes, &content)
                    {
                        self.errors.push(ParseError {
                            message,
                            file: self.current_file.clone(),
                            line: Some(directive_line),
                            definition: None,
                        });
                        return Ok(());
                    }
                    if parse_as_spice
                        && let Err(message) = self.record_expanded_source_bytes(bytes.len())
                    {
                        self.errors.push(ParseError {
                            message,
                            file: self.current_file.clone(),
                            line: Some(directive_line),
                            definition: None,
                        });
                        return Ok(());
                    }
                    let saved_file = self.current_file.take();
                    let saved_dir = self.base_dir.clone();

                    self.current_file = Some(canonical_path.clone());
                    self.base_dir = canonical_path
                        .parent()
                        .unwrap_or(Path::new("."))
                        .to_path_buf();
                    self.include_depth += 1;
                    self.include_stack.push(canonical_path.clone());
                    let parse_result = if parse_as_spice {
                        self.parse_source_content(&content, abort)
                    } else {
                        Ok(())
                    };

                    self.include_stack.pop();
                    self.include_depth -= 1;
                    self.current_file = saved_file;
                    self.base_dir = saved_dir;
                    parse_result?;
                }
                Err(error) => {
                    self.errors.push(ParseError {
                        message: format!(
                            "Failed to decode include file '{}': {error}",
                            canonical_path.display()
                        ),
                        file: self.current_file.clone(),
                        line: Some(directive_line),
                        definition: None,
                    });
                }
            },
            Err(e) => {
                self.errors.push(ParseError {
                    message: format!(
                        "Failed to read include file '{}': {e}",
                        canonical_path.display()
                    ),
                    file: self.current_file.clone(),
                    line: Some(directive_line),
                    definition: None,
                });
            }
        }
        Ok(())
    }

    fn process_authenticated_dependency(
        &mut self,
        include_literal: &str,
        directive_line: usize,
        parse_as_spice: bool,
        abort: &dyn AbortSignal,
    ) -> io::Result<()> {
        ensure_library_parse_not_aborted(abort)?;
        if self.include_depth >= self.max_include_depth {
            self.errors.push(ParseError {
                message: format!(
                    "Maximum include depth ({}) exceeded",
                    self.max_include_depth
                ),
                file: self.current_file.clone(),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        }
        let Some(owner) = self.current_file.clone() else {
            self.errors.push(ParseError {
                message: "Authenticated dependency has no owning source identity".to_owned(),
                file: None,
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        };
        let requested_path = match crate::netlist::normalize_source_path_literal(include_literal) {
            Ok(path) => path,
            Err(error) => {
                self.errors.push(ParseError {
                    message: format!("Invalid authenticated dependency path: {error}"),
                    file: Some(owner),
                    line: Some(directive_line),
                    definition: None,
                });
                return Ok(());
            }
        };
        let target = self
            .authenticated_dependencies
            .as_ref()
            .and_then(|dependencies| {
                dependencies
                    .get(&(owner.clone(), requested_path.clone()))
                    .cloned()
            });
        let Some(target) = target else {
            self.errors.push(ParseError {
                message: format!(
                    "Authenticated dependency '{}' has no retained resolution edge",
                    requested_path
                ),
                file: Some(owner),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        };
        let bytes = self
            .authenticated_sources
            .as_ref()
            .and_then(|sources| sources.get(&target).cloned());
        let Some(bytes) = bytes else {
            self.errors.push(ParseError {
                message: format!(
                    "Authenticated dependency target '{}' has no retained source bytes",
                    target.display()
                ),
                file: Some(owner),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        };
        if let Err(message) =
            self.record_resolved_dependency(owner.clone(), &requested_path, target.clone())
        {
            self.errors.push(ParseError {
                message,
                file: Some(owner),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        }
        if self.include_stack.contains(&target) {
            let mut cycle = self
                .include_stack
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>();
            cycle.push(target.display().to_string());
            self.errors.push(ParseError {
                message: format!("Cyclic include dependency: {}", cycle.join(" -> ")),
                file: Some(owner),
                line: Some(directive_line),
                definition: None,
            });
            return Ok(());
        }
        let content = match crate::netlist::decode_source_bytes(&bytes) {
            Ok(content) => content,
            Err(error) => {
                self.errors.push(ParseError {
                    message: format!(
                        "Failed to decode authenticated dependency '{}': {error}",
                        target.display()
                    ),
                    file: Some(owner),
                    line: Some(directive_line),
                    definition: None,
                });
                return Ok(());
            }
        };
        let saved_file = self.current_file.replace(target.clone());
        let saved_dir = std::mem::replace(
            &mut self.base_dir,
            target.parent().unwrap_or(Path::new(".")).to_path_buf(),
        );
        self.include_depth += 1;
        self.include_stack.push(target.clone());
        if let Err(message) = self.record_resolved_source(target, &bytes, &content) {
            self.errors.push(ParseError {
                message,
                file: Some(owner),
                line: Some(directive_line),
                definition: None,
            });
            self.include_stack.pop();
            self.include_depth -= 1;
            self.current_file = saved_file;
            self.base_dir = saved_dir;
            return Ok(());
        }
        if parse_as_spice && let Err(message) = self.record_expanded_source_bytes(bytes.len()) {
            self.errors.push(ParseError {
                message,
                file: Some(owner),
                line: Some(directive_line),
                definition: None,
            });
            self.include_stack.pop();
            self.include_depth -= 1;
            self.current_file = saved_file;
            self.base_dir = saved_dir;
            return Ok(());
        }
        let parse_result = if parse_as_spice {
            self.parse_source_content(&content, abort)
        } else {
            Ok(())
        };
        self.include_stack.pop();
        self.include_depth -= 1;
        self.current_file = saved_file;
        self.base_dir = saved_dir;
        parse_result
    }

    /// Parse .subckt start line
    fn parse_subckt_start(
        &self,
        line: &str,
        line_number: usize,
    ) -> Result<ParsedSubcircuit, String> {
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

        let mut optional_mode = false;
        while index < fields.len() {
            let field = fields[index].as_str();
            if super::parser::is_subcircuit_params_marker(field) {
                optional_mode = false;
                index += 1;
                continue;
            }
            if super::parser::is_subcircuit_optional_marker(field) {
                optional_mode = true;
                index += 1;
                continue;
            }
            if optional_mode {
                index += 1;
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
        subckt.parameters = params;
        subckt.parameter_defaults = parameter_defaults;
        subckt.source_line = Some(line_number);
        Ok(subckt)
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
    fn parse_model_line(&self, line: &str) -> Result<ParsedModel, String> {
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
            self.parse_model_parameters(parameter_text, &mut model)?;
        }

        // Extract level and version
        if model.string_params.contains_key("level") {
            return Err(format!(
                ".model '{}' LEVEL must be a non-negative integer",
                model.name
            ));
        }
        model.level = match model.get_param("level") {
            Some(level) if level >= 0.0 && level.fract() == 0.0 && level <= f64::from(u32::MAX) => {
                Some(level as u32)
            }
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
    fn parse_model_parameters(
        &self,
        params_str: &str,
        model: &mut ParsedModel,
    ) -> Result<(), String> {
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
    fn build_result(&self) -> LibParseResult {
        LibParseResult {
            sections: self.sections.clone(),
            top_level_models: self.top_level_models.clone(),
            top_level_subcircuits: self.top_level_subcircuits.clone(),
            errors: self.errors.clone(),
            encrypted: self.encrypted.clone(),
            resolved_sources: self.resolved_sources.clone(),
            resolved_dependencies: self.resolved_dependencies.clone(),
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
/// The bytes are parsed by [`LibParser`] itself, so `.endl` behaves exactly as
/// it does when the library is loaded: a section left open at end of file is
/// not declared, while one displaced by a second `.lib` opener is. Nothing is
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
    // A synthetic root: the closure holds exactly these bytes, so no include
    // inside them can resolve and no path is ever handed to the filesystem.
    let root = PathBuf::from("library.lib");
    LibParser::new(".")
        .parse_authenticated_closure(root.clone(), [(root, source.to_vec())], [])
        .map(|result| {
            result
                .sections
                .iter()
                .map(|section| LibSectionSummary {
                    name: section.name.clone(),
                    model_count: section.models.len(),
                    subcircuit_count: section.subcircuits.len(),
                })
                .collect()
        })
        .unwrap_or_default()
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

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
                .any(|error| error.message.contains(".lib TT")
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
        assert!(rejected.errors.iter().any(|error| {
            error
                .message
                .contains("Maximum include depth (64) exceeded")
                && error.line == Some(1)
        }));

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
            result
                .errors
                .iter()
                .any(|error| { error.message.contains("has no retained resolution edge") })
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
        let include_bytes = std::fs::metadata(&included)
            .expect("include metadata")
            .len() as usize;
        assert!(
            root_bytes < include_bytes,
            "fixture must isolate include limit"
        );
        let include_limits =
            ResourceLimits::default().with(|limits| limits.max_netlist_bytes = root_bytes);
        let include_result = LibParser::new(&directory)
            .with_resource_limits(include_limits)
            .parse_file(&root)
            .expect("bounded root source itself reads");
        assert!(!include_result.is_ok());
        assert!(
            include_result.errors.iter().any(|error| {
                error.message.contains("dependency_source_bytes")
                    && error.message.contains(&include_bytes.to_string())
            }),
            "{:?}",
            include_result.errors
        );
        assert!(include_result.find_model("bounded_n").is_none());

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
    fn file_parser_bounds_source_count_and_honors_abort() {
        use crate::abort_signal::{CountingAbort, ImmediateAbort};

        let directory = unique_lib_parser_temp_dir("source-file-limit");
        std::fs::create_dir_all(&directory).expect("temporary directory is created");
        std::fs::write(directory.join("one.inc"), ".model one NMOS (LEVEL=1)\n")
            .expect("first include source is written");
        std::fs::write(directory.join("two.inc"), ".model two NMOS (LEVEL=1)\n")
            .expect("second include source is written");
        let root = directory.join("root.lib");
        std::fs::write(&root, ".include one.inc\n.include two.inc\n")
            .expect("root library source is written");

        let result = LibParser::new(&directory)
            .with_max_source_files(2)
            .parse_file(&root)
            .expect("root and first dependency remain readable");
        assert!(!result.is_ok());
        assert!(
            result
                .errors
                .iter()
                .any(|error| error.message.contains("source file limit")),
            "{:?}",
            result.errors
        );
        assert!(result.find_model("one").is_some());
        assert!(result.find_model("two").is_none());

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
        let limits = ResourceLimits::default()
            .with(|limits| limits.max_expanded_source_bytes = root_bytes + include_bytes);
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
}
