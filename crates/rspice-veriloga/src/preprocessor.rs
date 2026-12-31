//! Verilog-A Preprocessor
//!
//! Implements a full C-like preprocessor for Verilog-A source files.
//! Handles:
//! - `include "file"` / `include <file>` - File inclusion
//! - `define NAME value` - Macro definitions
//! - `define NAME(args) value` - Parameterized macros
//! - `ifdef NAME` / `ifndef NAME` / `else` / `elsif NAME` / `endif` - Conditionals
//! - `undef NAME` - Undefine macros
//!
//! This preprocessor runs before lexing, producing a single expanded source string.

use crate::source::display_path;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

mod admission;
mod line;
pub(crate) use line::Locations;
mod noise;
pub use noise::SpectrumParameters;
mod origins;
pub(crate) use origins::Origin;
pub(crate) mod reading;
mod release_patch;
pub use admission::{BoundedFileSystemSourceProvider, SourceResource, SourceResourceLimit};
pub use release_patch::{
    ReleasePatchError, VERILOGA_COMPILE_PROFILE_FILE_NAME, patch_shipped_source,
};

/// `__rspice_library (name);`, written ahead of each file of a unit a library
/// map arranged: the file's modules are cells of library `name`.
pub(crate) const LIBRARY_MARKER: &str = "__rspice_library";
/// `__rspice_libraries (a, b, ...);`, written once at the head of such a
/// unit: the map's libraries in declaration order.
pub(crate) const LIBRARY_ORDER_MARKER: &str = "__rspice_libraries";

/// Origin of an exact source document consumed by preprocessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceDocumentOrigin {
    /// The document was returned by the caller-selected source provider.
    Provider,
    /// The document is one of RSpice's versioned Verilog-AMS standard headers.
    BuiltIn,
}

/// Exact source document returned by a [`SourceProvider`].
///
/// `logical_path` is the provider's stable identity for the document. A
/// provider must return identical UTF-8 source whenever it returns the same
/// logical path during one preprocessing operation. The preprocessor enforces
/// that contract before publishing dependency metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDocument {
    pub logical_path: PathBuf,
    pub source: String,
    pub origin: SourceDocumentOrigin,
}

impl SourceDocument {
    pub fn provided(logical_path: impl Into<PathBuf>, source: impl Into<String>) -> Self {
        Self {
            logical_path: logical_path.into(),
            source: source.into(),
            origin: SourceDocumentOrigin::Provider,
        }
    }
}

/// Resource bounds advertised by a source provider.
///
/// File-system preprocessing keeps the historical unbounded behavior. Virtual
/// and remotely supplied providers should use finite values so hostile source
/// graphs cannot exhaust memory or recurse without bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceProviderLimits {
    pub max_dependencies: usize,
    pub max_total_source_bytes: usize,
    pub max_include_depth: usize,
    pub max_expanded_bytes: usize,
}

impl SourceProviderLimits {
    pub const UNBOUNDED: Self = Self {
        max_dependencies: usize::MAX,
        max_total_source_bytes: usize::MAX,
        max_include_depth: usize::MAX,
        max_expanded_bytes: usize::MAX,
    };
}

/// Deterministic source-loading boundary used by the Verilog-A preprocessor.
///
/// Implementations decide where source comes from; preprocessing itself never
/// falls through to another provider. Returning `None` from `resolve_include`
/// allows the preprocessor to try its versioned built-in standard headers and
/// then report a missing include. Implementations must not return different
/// contents for the same logical path during a preprocessing operation.
pub trait SourceProvider {
    fn load_root(&self, requested: &Path) -> Result<SourceDocument, PreprocessorError>;

    fn resolve_include(
        &self,
        including_file: Option<&Path>,
        include_paths: &[PathBuf],
        requested: &str,
    ) -> Result<Option<SourceDocument>, PreprocessorError>;

    /// Roots searched after the including file's directory. Only called
    /// to explain a missing header. Sealed providers use logical names.
    fn diagnostic_include_paths(&self, configured: &[PathBuf]) -> Vec<String> {
        configured.iter().map(|path| display_path(path)).collect()
    }

    /// Poll before preprocessing a document or logical line.
    fn checkpoint(&self) -> Result<(), PreprocessorError> {
        Ok(())
    }

    fn limits(&self) -> SourceProviderLimits {
        SourceProviderLimits::UNBOUNDED
    }
}

/// Source provider preserving filesystem include resolution for regular files.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileSystemSourceProvider;

impl FileSystemSourceProvider {
    fn load_path(path: &Path) -> Result<SourceDocument, PreprocessorError> {
        use std::io::Read as _;

        let io_error = |error| PreprocessorError::from_io(error, path);
        let canonical = path.canonicalize().map_err(io_error)?;
        let (mut file, metadata) = open_regular_source(&canonical).map_err(io_error)?;
        let mut source = String::new();
        let capacity = usize::try_from(metadata.len())
            .map_err(|error| io_error(std::io::Error::other(error)))?;
        source
            .try_reserve(capacity)
            .map_err(|error| io_error(std::io::Error::other(error)))?;
        file.read_to_string(&mut source).map_err(io_error)?;
        let source = release_patch::patch_shipped_file(&canonical, source)?;
        Ok(SourceDocument::provided(canonical, source))
    }
}

/// Open a filesystem source without waiting for a FIFO writer. Check the
/// opened descriptor as well as the path so replacement during open cannot
/// bypass the regular-file requirement. Symlinks to regular files still work.
fn open_regular_source(path: &Path) -> std::io::Result<(std::fs::File, std::fs::Metadata)> {
    fn ensure_regular(metadata: &std::fs::Metadata) -> std::io::Result<()> {
        if metadata.is_file() {
            Ok(())
        } else {
            Err(std::io::Error::other("source must be a regular file"))
        }
    }
    ensure_regular(&std::fs::metadata(path)?)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    ensure_regular(&metadata)?;
    Ok((file, metadata))
}

impl SourceProvider for FileSystemSourceProvider {
    fn load_root(&self, requested: &Path) -> Result<SourceDocument, PreprocessorError> {
        Self::load_path(requested)
    }

    fn resolve_include(
        &self,
        including_file: Option<&Path>,
        include_paths: &[PathBuf],
        requested: &str,
    ) -> Result<Option<SourceDocument>, PreprocessorError> {
        if let Some(parent) = including_file.and_then(Path::parent) {
            let candidate = parent.join(requested);
            if include_candidate_exists(&candidate)? {
                return Self::load_path(&candidate).map(Some);
            }
        }

        for include_path in include_paths {
            let candidate = include_path.join(requested);
            if include_candidate_exists(&candidate)? {
                return Self::load_path(&candidate).map(Some);
            }
        }

        Ok(None)
    }
}

// A broken link or an inaccessible entry occupies its place in the include
// search order. Only absence permits falling through to a later directory or
// a built-in header; replacing an unreadable model with another changes it.
fn include_candidate_exists(path: &Path) -> Result<bool, PreprocessorError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(PreprocessorError::from_io(error, path)),
    }
}

/// Exact dependency record captured during provider-backed preprocessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreprocessedDependency {
    pub logical_path: PathBuf,
    pub source: String,
    pub origin: SourceDocumentOrigin,
}

/// One include edge actually traversed by preprocessing.
///
/// Unlike a textual scan, this records only directives selected by active
/// conditional compilation and resolved by the configured source provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreprocessedInclude {
    pub including_path: PathBuf,
    pub requested_path: String,
    pub include_index: usize,
    pub included_path: PathBuf,
}

/// Source origin for one contiguous range of the expanded compiler input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreprocessedSourceSegment {
    pub origin: Option<Origin>,
    pub expanded_start: usize,
    pub expanded_end: usize,
    pub logical_path: PathBuf,
    pub source_line: usize,
}

/// Expanded compiler input paired with its exact source-origin map.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PreprocessedSource {
    pub source: String,
    pub segments: Vec<PreprocessedSourceSegment>,
    pub locations: Locations,
}

impl PreprocessedSource {
    fn push_source(&mut self, source: &str, logical_path: &Path, first_source_line: usize) {
        for (line_offset, line) in source.split_inclusive('\n').enumerate() {
            let expanded_start = self.source.len();
            self.source.push_str(line);
            self.segments.push(PreprocessedSourceSegment {
                origin: None,
                expanded_start,
                expanded_end: self.source.len(),
                logical_path: logical_path.to_path_buf(),
                source_line: first_source_line.saturating_add(line_offset),
            });
        }
        if !source.is_empty() && !source.ends_with('\n') {
            // `split_inclusive` already emitted the final unterminated line.
            debug_assert_eq!(
                self.segments.last().map(|segment| segment.expanded_end),
                Some(self.source.len())
            );
        }
    }

    /// `source` before everything expanded so far, as a segment of its own
    /// so the text after it keeps its columns.
    fn prepend_source(&mut self, source: &str, logical_path: &Path, source_line: usize) {
        let length = source.len();
        self.source.insert_str(0, source);
        self.locations.shift(length);
        for segment in &mut self.segments {
            segment.expanded_start += length;
            segment.expanded_end += length;
        }
        self.segments.insert(
            0,
            PreprocessedSourceSegment {
                origin: None,
                expanded_start: 0,
                expanded_end: length,
                logical_path: logical_path.to_path_buf(),
                source_line,
            },
        );
    }

    fn append(&mut self, mut nested: Self) {
        let offset = self.source.len();
        self.source.push_str(&nested.source);
        self.locations.append(nested.locations, offset);
        for segment in &mut nested.segments {
            segment.expanded_start = segment.expanded_start.saturating_add(offset);
            segment.expanded_end = segment.expanded_end.saturating_add(offset);
        }
        self.segments.extend(nested.segments);
    }

    pub(crate) fn segment_at(&self, offset: usize) -> Option<&PreprocessedSourceSegment> {
        let index = self
            .segments
            .partition_point(|segment| segment.expanded_end <= offset);
        self.segments
            .get(index)
            .filter(|segment| segment.expanded_start <= offset && offset < segment.expanded_end)
            .or_else(|| {
                (offset == self.source.len())
                    .then(|| self.segments.last())
                    .flatten()
            })
    }
}

/// Error type for preprocessor errors
#[derive(Debug, Clone)]
pub struct PreprocessorError {
    pub message: String,
    pub file: Option<PathBuf>,
    pub line: usize,
    /// One-based column on `line`, when the error is about one construct on it.
    pub column: Option<usize>,
    /// Structured admission failure, independent of human diagnostic text.
    pub resource_limit: Option<SourceResourceLimit>,
    pub cancelled: bool,
    /// Original loader failure, retained across cloned diagnostics so hosts
    /// can distinguish filesystem errors from invalid Verilog-A source.
    pub io_error: Option<std::sync::Arc<std::io::Error>>,
}

impl std::fmt::Display for PreprocessorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.file, self.column) {
            (Some(path), Some(column)) => write!(
                f,
                "{}:{}:{column}: {}",
                display_path(path),
                self.line,
                self.message
            ),
            (Some(path), None) => {
                write!(f, "{}:{}: {}", display_path(path), self.line, self.message)
            }
            (None, Some(column)) => write!(f, "line {}:{column}: {}", self.line, self.message),
            (None, None) => write!(f, "line {}: {}", self.line, self.message),
        }
    }
}

impl std::error::Error for PreprocessorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.io_error
            .as_deref()
            .map(|error| error as &(dyn std::error::Error + 'static))
    }
}

/// The one-based column on `line` of the construct `message` is about: the
/// `` `name `` it names, an unterminated comment's `/*`, or else the line's
/// first character, where its directive starts.
fn error_column(message: &str, line: &str) -> usize {
    let named = message.split('`').nth(1).map(|rest| {
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
            .unwrap_or(rest.len());
        format!("`{}", &rest[..end])
    });
    let at = named
        .filter(|named| named.len() > 1)
        .and_then(|named| line.find(&named))
        .or_else(|| {
            message
                .starts_with("Unterminated block comment")
                .then(|| line.find("/*"))
                .flatten()
        })
        .unwrap_or(line.len() - line.trim_start().len());
    line[..at].chars().count() + 1
}

impl PreprocessorError {
    /// Stable diagnostic code for this refusal.
    pub fn code(&self) -> &'static str {
        if self.cancelled {
            "VA-INPUT-CANCELLED"
        } else if self.resource_limit.is_some() {
            "VA-INPUT-RESOURCE-LIMIT"
        } else if self.io_error.is_some() {
            "VA-INPUT-IO"
        } else {
            "VA-INPUT-PREPROCESS"
        }
    }

    pub fn new(message: impl Into<String>, file: Option<PathBuf>, line: usize) -> Self {
        Self {
            message: message.into(),
            file,
            line,
            column: None,
            resource_limit: None,
            cancelled: false,
            io_error: None,
        }
    }

    pub fn from_io(source: std::io::Error, file: impl Into<PathBuf>) -> Self {
        let mut error = Self::new(source.to_string(), Some(file.into()), 0);
        error.io_error = Some(std::sync::Arc::new(source));
        error
    }

    pub fn resource_limit(
        resource: SourceResource,
        requested: usize,
        limit: usize,
        file: Option<PathBuf>,
        line: usize,
    ) -> Self {
        let failure = SourceResourceLimit {
            resource,
            requested,
            limit,
        };
        let mut error = Self::new(failure.to_string(), file, line);
        error.resource_limit = Some(failure);
        error
    }

    /// Whether this is the refusal of a backtick name that is neither a
    /// defined macro nor a directive.
    pub fn names_an_undefined_macro(&self) -> bool {
        self.message.starts_with("undefined macro `")
            || self
                .message
                .starts_with("unknown compiler directive or undefined macro `")
            || self.message.starts_with("unknown compiler directive `")
    }

    pub fn cancelled() -> Self {
        let mut error = Self::new("source preprocessing was cancelled", None, 0);
        error.cancelled = true;
        error
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MacroArgumentDelimiter {
    Invocation,
    Parenthesis,
    Brace,
    Bracket,
}

impl MacroArgumentDelimiter {
    const fn opening(self) -> char {
        match self {
            Self::Invocation | Self::Parenthesis => '(',
            Self::Brace => '{',
            Self::Bracket => '[',
        }
    }

    const fn closing(self) -> char {
        match self {
            Self::Invocation | Self::Parenthesis => ')',
            Self::Brace => '}',
            Self::Bracket => ']',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MacroArgumentParseError {
    MissingInvocationClose,
    UnterminatedString,
    UnmatchedClosing(char),
    MismatchedClosing {
        found: char,
        open: MacroArgumentDelimiter,
    },
    Unclosed(MacroArgumentDelimiter),
}

impl std::fmt::Display for MacroArgumentParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingInvocationClose => {
                write!(f, "macro invocation is missing its closing ')'")
            }
            Self::UnterminatedString => {
                write!(
                    f,
                    "macro invocation contains an unterminated string literal"
                )
            }
            Self::UnmatchedClosing(found) => write!(
                f,
                "macro invocation contains unmatched closing delimiter '{found}'"
            ),
            Self::MismatchedClosing { found, open } => write!(
                f,
                "macro invocation closes '{}' with '{found}'; expected '{}'",
                open.opening(),
                open.closing()
            ),
            Self::Unclosed(open) => write!(
                f,
                "macro invocation has unclosed delimiter '{}'; expected '{}'",
                open.opening(),
                open.closing()
            ),
        }
    }
}

/// Macro definition with optional parameters
#[derive(Debug, Clone)]
pub struct MacroDef {
    /// Parameter names (empty for simple macros)
    pub params: Vec<String>,
    /// Replacement text
    pub body: String,
}

impl MacroDef {
    pub fn simple(body: impl Into<String>) -> Self {
        Self {
            params: Vec::new(),
            body: body.into(),
        }
    }

    pub fn with_params(params: Vec<String>, body: impl Into<String>) -> Self {
        Self {
            params,
            body: body.into(),
        }
    }

    /// Substitute arguments into this definition without expanding nested macro uses.
    pub fn expand(&self, args: &[String]) -> String {
        let mut result = String::with_capacity(self.body.len());
        self.append_to(&self.substitutions(), args, &mut result, usize::MAX)
            .expect("an unbounded macro expansion cannot exceed its limit");
        finish_macro_quotes(result, None, None)
    }

    // Match only original tokens. Each occurrence points directly to its
    // argument, so replacement text never becomes another formal's input.
    fn substitutions(&self) -> Box<[Substitution]> {
        if self.params.is_empty() && !self.body.contains("``") {
            return Box::default();
        }
        let mut substitutions = Vec::new();
        let mut cursor = TextCursor {
            text: &self.body,
            at: 0,
        };
        while let Some((start, token)) = cursor.macro_token(true) {
            let argument = if token == "``" {
                None // The concatenation operator contributes no text.
            } else if let Some(index) = self.params.iter().position(|p| p == token) {
                Some(index)
            } else {
                continue;
            };
            substitutions.push(Substitution {
                span: start..cursor.at,
                argument,
            });
        }
        substitutions.into_boxed_slice()
    }

    fn append_to(
        &self,
        substitutions: &[Substitution],
        args: &[impl AsRef<str>],
        result: &mut String,
        max_bytes: usize,
    ) -> Result<(), ()> {
        let mut copied = 0;
        for sub in substitutions {
            push_str_bounded(result, &self.body[copied..sub.span.start], max_bytes)?;
            if let Some(index) = sub.argument {
                let actual = args
                    .get(index)
                    .map_or(&self.body[sub.span.clone()], AsRef::as_ref);
                push_str_bounded(result, actual, max_bytes)?;
            }
            copied = sub.span.end;
        }
        push_str_bounded(result, &self.body[copied..], max_bytes)
    }
}

struct Substitution {
    span: std::ops::Range<usize>,
    argument: Option<usize>,
}

/// A level of conditional compilation. The active flag includes all parents.
#[derive(Clone)]
struct Conditional {
    active: bool,
    taken: bool,
    saw_else: bool,
    line: usize,
}

fn active(levels: &[Conditional]) -> bool {
    levels.last().is_none_or(|level| level.active)
}

/// Compile once per definition, including definitions supplied by the host.
struct DefinedMacro {
    // Source F() requires parentheses even though its parameter list is empty.
    function_like: bool,
    // An open conditional may guard the remainder of the caller's line.
    opens_conditional: bool,
    // SV defaults are raw text, expanded only if substituted at a call.
    // Keep ordinary definitions allocation-free for this field.
    defaults: Box<[(usize, Box<str>)]>,
    site: Option<std::sync::Arc<origins::Definition>>,
    def: MacroDef,
    substitutions: Box<[Substitution]>,
}

/// IEEE 1800-2017 §22.5.1. Keep the macro quotes open while rescanning
/// nested invocations, then emit ordinary and escaped quotes. Literal strings
/// and the operators they contain are skipped by the same scanner.
fn finish_macro_quotes(
    text: String,
    trace: Option<&mut reading::ExpansionTrace>,
    mut origins: Option<&mut origins::Trace>,
) -> String {
    if !text.contains("`\"") {
        return text;
    }
    if let Some(o) = origins.as_deref_mut() {
        o.begin();
    }
    let mut cursor = TextCursor { text: &text, at: 0 };
    let mut edits = Vec::new();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    while let Some((start, token)) = cursor.macro_token(false) {
        let quote = match token {
            "`\"" => "\"",
            "`\\`\"" => "\\\"",
            _ => continue,
        };
        out.push_str(&text[copied..start]);
        let before = out.len();
        out.push_str(quote);
        if trace.is_some() {
            edits.push((start..cursor.at, before..out.len()));
        }
        if let Some(trace) = origins.as_deref_mut() {
            trace.edit(start..cursor.at, before..out.len(), None);
        }
        copied = cursor.at;
    }
    out.push_str(&text[copied..]);
    if let Some(trace) = trace {
        trace.pass(&edits);
    }
    out
}

fn push_str_bounded(result: &mut String, value: &str, max_bytes: usize) -> Result<(), ()> {
    let next_len = result.len().checked_add(value.len()).ok_or(())?;
    if next_len > max_bytes {
        return Err(());
    }
    result.push_str(value);
    Ok(())
}

/// Verilog-A Preprocessor
pub struct Preprocessor {
    pub(crate) icarus_extensions: bool,
    /// A `` `__FILE__ `` expansion makes this compilation unit depend on the
    /// spelling of its source paths, even after preprocessing.
    expanded_file_name: std::sync::atomic::AtomicBool,
    /// Defined macros
    macros: HashMap<String, DefinedMacro>,
    /// Include search paths
    include_paths: Vec<PathBuf>,
    string_overrides: SpectrumParameters,
    selected_spectra: SpectrumParameters,
    /// Files currently being included (for circular detection)
    include_stack: HashSet<PathBuf>,
    /// Current file being processed
    current_file: Option<PathBuf>,
    /// Presumed location of the current document, scoped to this include.
    presumed: Option<std::sync::Arc<line::Directive>>,
    /// Canonical dependency set encountered during preprocessing.
    dependencies: BTreeSet<PathBuf>,
    /// Exact dependencies in first-load traversal order.
    dependency_documents: Vec<PreprocessedDependency>,
    /// Exact include edges traversed in compiler order.
    include_graph: Vec<PreprocessedInclude>,
    /// Exact content indexed by logical path, used to enforce provider
    /// determinism even when a guarded header is included repeatedly.
    dependency_content: BTreeMap<PathBuf, String>,
    /// Total bytes across unique dependency documents.
    dependency_source_bytes: usize,
    /// The `` `begin_keywords `` stack (IEEE 1800-2017 section 22.14), with
    /// the set a SystemVerilog file's name selects pushed for its text.
    keyword_stack: Vec<crate::keyword_sets::KeywordSet>,
    /// The depth the file being read started at: its `` `end_keywords ``
    /// cannot close a region another file opened.
    keyword_floor: usize,
    /// What an editor's reading of the source records of this pass, when
    /// one asked for it; a compile records nothing. A reading also reads
    /// past what a compile refuses on a line of code: an undefined macro is
    /// left out, and a line that does not expand is read as blank.
    pub(crate) recorder: Option<Box<reading::Recorder>>,
}

impl Default for Preprocessor {
    fn default() -> Self {
        Self::new()
    }
}

impl Preprocessor {
    /// Create a new preprocessor with standard definitions
    pub fn new() -> Self {
        let mut pp = Self {
            icarus_extensions: false,
            expanded_file_name: std::sync::atomic::AtomicBool::new(false),
            macros: HashMap::new(),
            include_paths: Vec::new(),
            string_overrides: Default::default(),
            selected_spectra: Default::default(),
            include_stack: HashSet::new(),
            current_file: None,
            presumed: None,
            dependencies: BTreeSet::new(),
            dependency_documents: Vec::new(),
            include_graph: Vec::new(),
            dependency_content: BTreeMap::new(),
            dependency_source_bytes: 0,
            keyword_stack: Vec::new(),
            keyword_floor: 0,
            recorder: None,
        };

        // Add standard Verilog-AMS predefined macros
        for name in VAMS_MACROS {
            pp.define(name, MacroDef::simple("1"));
        }
        use rspice_veriloga_runtime::real_net::RealSlot;
        for (name, state) in [("wrealXState", RealSlot::X), ("wrealZState", RealSlot::Z)] {
            pp.define(
                name,
                MacroDef::simple(format!("$bitstoreal(64'h{:016x})", state.to_bits())),
            );
        }

        pp
    }

    /// Add an include search path
    pub fn add_include_path(&mut self, path: impl Into<PathBuf>) {
        self.include_paths.push(path.into());
    }

    /// Define a macro
    pub fn define(&mut self, name: impl Into<String>, def: MacroDef) {
        let substitutions = def.substitutions();
        let opens_conditional = def.body.contains("`if")
            && invoked_macro_names(&def.body).fold(0usize, |depth, name| match name {
                "ifdef" | "ifndef" => depth + 1,
                "endif" => depth.saturating_sub(1),
                _ => depth,
            }) > 0;
        self.macros.insert(
            name.into(),
            DefinedMacro {
                function_like: !def.params.is_empty(),
                opens_conditional,
                defaults: Box::default(),
                def,
                substitutions,
                site: None,
            },
        );
    }

    /// Check if a macro is defined
    pub fn is_defined(&self, name: &str) -> bool {
        self.macros.contains_key(name)
    }

    /// Remove a macro for a tool-level profile (including `-U`).
    pub fn undefine(&mut self, name: &str) {
        self.macros.remove(name);
    }

    /// Preprocess a file, returning the expanded source
    pub fn preprocess_file(&mut self, path: &Path) -> Result<String, PreprocessorError> {
        self.preprocess_provider_root(&FileSystemSourceProvider, path)
    }

    /// Preprocess a host file while enforcing the caller's complete closure
    /// limits. This is used when importing third-party model trees: ordinary
    /// compiler entry points remain unbounded unless their own contract says
    /// otherwise, while acquisition cannot traverse an arbitrary host tree.
    /// Byte and dependency limits apply before loading documents into memory.
    pub fn preprocess_file_with_limits(
        &mut self,
        path: &Path,
        limits: SourceProviderLimits,
    ) -> Result<String, PreprocessorError> {
        self.preprocess_file_with_limits_mapped(path, limits)
            .map(|source| source.source)
    }

    pub(crate) fn preprocess_file_with_limits_mapped(
        &mut self,
        path: &Path,
        limits: SourceProviderLimits,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        let provider = BoundedFileSystemSourceProvider::new(
            limits,
            usize::MAX,
            usize::MAX,
            &crate::NoPipelineControl,
        );
        self.preprocess_provider_root_mapped(&provider, path)
    }

    /// Preprocess a provider-backed root and capture its exact dependency
    /// closure. This is the common loading path for file and virtual sources.
    pub fn preprocess_provider_root(
        &mut self,
        provider: &dyn SourceProvider,
        root: &Path,
    ) -> Result<String, PreprocessorError> {
        self.preprocess_provider_root_mapped(provider, root)
            .map(|preprocessed| preprocessed.source)
    }

    /// Expand the roots as one ordered compilation unit, retaining all
    /// dependencies and any path-sensitive predefined macro expansions.
    pub fn preprocess_provider_unit(
        &mut self,
        provider: &dyn SourceProvider,
        roots: &[&Path],
        libraries: Option<&crate::UnitLibraries>,
    ) -> Result<String, PreprocessorError> {
        self.preprocess_provider_roots_mapped(provider, roots, libraries)
            .map(|(unit, _)| unit.source)
    }

    pub(crate) fn preprocess_provider_root_mapped(
        &mut self,
        provider: &dyn SourceProvider,
        root: &Path,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        self.reset_dependency_capture();
        provider.checkpoint()?;
        let document = provider.load_root(root)?;
        let mut input = self.preprocess_document(provider, document, 1)?;
        self.capture_spectra(&mut input, provider)?;
        Ok(input)
    }

    /// Discover dependencies across a unit, including parameters passed
    /// between modules declared in different roots.
    pub fn collect_unit_dependencies(
        &mut self,
        provider: &dyn SourceProvider,
        roots: &[&Path],
    ) -> Result<(), PreprocessorError> {
        self.preprocess_provider_roots_mapped(provider, roots, None)
            .map(|_| ())
    }

    /// Preprocess several roots as one compilation unit, in order. Macros,
    /// `timescale` and the other compiler directives carry from one root into
    /// the next (IEEE 1364-2005 sections 19.3 and 19.8), and the dependency
    /// closure covers every root. Returns the expanded unit and the expanded
    /// byte range each root produced; each root starts on a line of its own.
    ///
    /// With `libraries`, the unit is the one a library map arranged (IEEE
    /// 1364-2005 clause 13): a [`LIBRARY_ORDER_MARKER`] heads it, each root
    /// begins with the [`LIBRARY_MARKER`] of its library, and the map's own
    /// `config` blocks follow the last root, in the library `work`.
    pub(crate) fn preprocess_provider_roots_mapped(
        &mut self,
        provider: &dyn SourceProvider,
        roots: &[&Path],
        libraries: Option<&crate::UnitLibraries>,
    ) -> Result<(PreprocessedSource, Vec<std::ops::Range<usize>>), PreprocessorError> {
        self.preprocess_unit_mapped(provider, roots, libraries, &[])
    }

    pub(crate) fn preprocess_bundle_mapped(
        &mut self,
        provider: &dyn SourceProvider,
        bundle: &crate::VirtualSourceBundle,
        roots: &[&Path],
    ) -> Result<(PreprocessedSource, Vec<std::ops::Range<usize>>), PreprocessorError> {
        if roots.is_empty() {
            self.preprocess_provider_root_mapped(provider, Path::new(bundle.root_path()))
                .map(|source| (source, Vec::new()))
        } else {
            self.preprocess_unit_mapped(provider, roots, None, bundle.root_languages())
        }
    }

    fn preprocess_unit_mapped(
        &mut self,
        provider: &dyn SourceProvider,
        roots: &[&Path],
        libraries: Option<&crate::UnitLibraries>,
        languages: &[Option<crate::ast::SourceLanguage>],
    ) -> Result<(PreprocessedSource, Vec<std::ops::Range<usize>>), PreprocessorError> {
        debug_assert!(languages.is_empty() || languages.len() == roots.len());
        self.reset_dependency_capture();
        let mut unit = PreprocessedSource::default();
        let mut ranges = Vec::with_capacity(roots.len());
        if let (Some(libraries), Some(first)) = (libraries, roots.first()) {
            let mut declared = libraries.declared.clone();
            if !declared.iter().any(|library| library == "work") {
                declared.push("work".into());
            }
            unit.push_source(
                &format!("{LIBRARY_ORDER_MARKER} ({});\n", declared.join(", ")),
                first,
                1,
            );
        }
        for (index, root) in roots.iter().enumerate() {
            provider.checkpoint()?;
            let document = provider.load_root(root)?;
            let logical_path = document.logical_path.clone();
            let mut expanded = self.preprocess_document_as(
                provider,
                document,
                1,
                languages.get(index).copied().flatten(),
            )?;
            if !expanded.source.is_empty() && !expanded.source.ends_with('\n') {
                let line = expanded
                    .segments
                    .last()
                    .map_or(1, |segment| segment.source_line);
                expanded.push_source("\n", &logical_path, line);
            }
            let start = unit.source.len();
            if let Some(library) = libraries.and_then(|libraries| libraries.files.get(index)) {
                unit.push_source(
                    &format!("{LIBRARY_MARKER} ({library});\n"),
                    &logical_path,
                    1,
                );
            }
            if let Some(recorder) = self.recorder.as_deref_mut() {
                recorder.prepended(unit.source.len());
            }
            // Include occurrences, file markers and separators all count.
            self.check_expanded_bytes(
                unit.source.len().saturating_add(expanded.source.len()),
                provider,
            )?;
            unit.append(expanded);
            ranges.push(start..unit.source.len());
        }
        for config in libraries.iter().flat_map(|libraries| &libraries.configs) {
            unit.push_source(
                &format!("{LIBRARY_MARKER} (work);\n"),
                &config.path,
                config.line,
            );
            unit.push_source(&config.text, &config.path, config.line);
            if !config.text.ends_with('\n') {
                unit.push_source("\n", &config.path, config.line);
            }
        }
        self.capture_spectra(&mut unit, provider)?;
        self.ensure_expanded_size(&unit.source, provider)?;
        Ok((unit, ranges))
    }

    /// Return canonical source/include dependencies captured during the most
    /// recent top-level `preprocess_file` call.
    pub fn dependencies(&self) -> Vec<PathBuf> {
        self.dependencies.iter().cloned().collect()
    }

    /// Consume and return the captured dependency list.
    pub fn take_dependencies(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.dependencies).into_iter().collect()
    }

    /// Return exact dependency documents in deterministic first-load order.
    pub fn dependency_documents(&self) -> &[PreprocessedDependency] {
        &self.dependency_documents
    }

    /// Consume exact dependency documents in deterministic first-load order.
    pub fn take_dependency_documents(&mut self) -> Vec<PreprocessedDependency> {
        self.dependency_content.clear();
        self.dependency_source_bytes = 0;
        std::mem::take(&mut self.dependency_documents)
    }

    /// Consume include edges actually resolved during the latest preprocessing.
    pub fn take_include_graph(&mut self) -> Vec<PreprocessedInclude> {
        std::mem::take(&mut self.include_graph)
    }

    fn reset_dependency_capture(&mut self) {
        *self.expanded_file_name.get_mut() = false;
        self.selected_spectra = Default::default();
        self.dependencies.clear();
        self.dependency_documents.clear();
        self.dependency_content.clear();
        self.include_graph.clear();
        self.dependency_source_bytes = 0;
        self.include_stack.clear();
        self.current_file = None;
        self.keyword_stack.clear();
        self.keyword_floor = 0;
    }

    /// The keyword set in force.
    fn keyword_set(&self) -> crate::keyword_sets::KeywordSet {
        self.keyword_stack.last().copied().unwrap_or_default()
    }

    /// Apply `` `begin_keywords "<specifier>" `` or `` `end_keywords ``
    /// (IEEE 1800-2017 section 22.14) to the stack, returning the marker that
    /// tells the lexer about a change of set.
    fn keyword_directive(
        &mut self,
        directive: &str,
        operand: &str,
        line: usize,
    ) -> Result<Option<String>, PreprocessorError> {
        let error =
            |message: String| PreprocessorError::new(message, self.current_file.clone(), line);
        let before = self.keyword_set();
        let cause = if directive == "begin_keywords" {
            let operand = operand.trim();
            let specifier = operand
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .filter(|specifier| !specifier.contains('"'))
                .ok_or_else(|| {
                    error(
                        "`begin_keywords takes one version specifier in quotes, such as \
                         \"1800-2017\" (IEEE 1800-2017 section 22.14)"
                            .into(),
                    )
                })?;
            use crate::keyword_sets::KeywordSet;
            let set = KeywordSet::from_specifier(specifier).map_err(error)?;
            let set = if specifier.starts_with("1364-")
                && self.keyword_stack.first() == Some(&KeywordSet::Verilog2005)
            {
                KeywordSet::Verilog2005
            } else {
                set
            };
            self.keyword_stack.push(set);
            format!("`begin_keywords \"{specifier}\"")
        } else {
            if !operand.trim().is_empty() {
                return Err(error("`end_keywords takes no operand".into()));
            }
            if self.keyword_stack.len() <= self.keyword_floor {
                return Err(error(
                    "`end_keywords has no `begin_keywords in this file to close; IEEE \
                     1800-2017 section 22.14 pairs each with the most recent one"
                        .into(),
                ));
            }
            self.keyword_stack.pop();
            "`end_keywords".to_owned()
        };
        let after = self.keyword_set();
        Ok((after != before).then(|| keyword_marker(after, &cause)))
    }

    fn preprocess_document(
        &mut self,
        provider: &dyn SourceProvider,
        document: SourceDocument,
        include_depth: usize,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        self.preprocess_document_as(provider, document, include_depth, None)
    }

    fn preprocess_document_as(
        &mut self,
        provider: &dyn SourceProvider,
        document: SourceDocument,
        include_depth: usize,
        language: Option<crate::ast::SourceLanguage>,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        provider.checkpoint()?;
        let limits = provider.limits();
        if include_depth > limits.max_include_depth {
            return Err(PreprocessorError::resource_limit(
                SourceResource::IncludeDepth,
                include_depth,
                limits.max_include_depth,
                Some(document.logical_path),
                0,
            ));
        }

        let logical_path = document.logical_path.clone();
        if logical_path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("osdi"))
        {
            return Err(PreprocessorError::new(
                format!(
                    "{} is a compiled OSDI model, which OpenVAF builds for ngspice; RSpice compiles Verilog-A from its source, so give the .va file it was built from",
                    logical_path.file_name().map_or_else(
                        || display_path(&logical_path),
                        |name| { name.to_string_lossy().into_owned() }
                    )
                ),
                Some(logical_path),
                0,
            ));
        }
        if self.include_stack.contains(&logical_path) {
            let mut chain = self
                .include_stack
                .iter()
                .map(|path| display_path(path))
                .collect::<Vec<_>>();
            chain.sort();
            chain.push(display_path(&logical_path));
            return Err(PreprocessorError::new(
                format!("Circular include detected: {}", chain.join(" -> ")),
                Some(logical_path),
                0,
            ));
        }

        self.record_dependency(provider, &document)?;
        self.preprocess_named_source(
            provider,
            logical_path,
            &document.source,
            include_depth,
            language,
        )
    }

    /// Standalone roots already belong to the caller. Borrow their text while
    /// sharing the same file boundaries and source maps as provider documents.
    fn preprocess_named_source(
        &mut self,
        provider: &dyn SourceProvider,
        logical_path: PathBuf,
        source: &str,
        include_depth: usize,
        language: Option<crate::ast::SourceLanguage>,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        // Providers search the including file's directory first. Visiting a
        // header must never add its directory to a sibling's search path.
        self.include_stack.insert(logical_path.clone());
        let previous_file = self.current_file.replace(logical_path.clone());
        // A SystemVerilog file's text is read under the 1800-2017 keywords
        // whoever includes it, and whatever its directives leave on the stack
        // is undone at its end, so an unbalanced `begin_keywords cannot leave
        // the next file in its set. A file of any other name inherits the
        // includer's set, as section 22.14 makes the directive lexical.
        use crate::keyword_sets::KeywordSet;
        let (depth, floor, before) = (
            self.keyword_stack.len(),
            self.keyword_floor,
            self.keyword_set(),
        );
        use crate::ast::SourceLanguage;
        let selected = match language {
            Some(SourceLanguage::SystemVerilog) => KeywordSet::SystemVerilog2017,
            Some(SourceLanguage::Verilog2005) => KeywordSet::Verilog2005,
            Some(SourceLanguage::VerilogAms) => KeywordSet::VerilogAms,
            None if KeywordSet::for_path(&logical_path) == KeywordSet::SystemVerilog2017 => {
                KeywordSet::SystemVerilog2017
            }
            None => before,
        };
        if selected != before {
            self.keyword_stack.push(selected);
        }
        self.keyword_floor = self.keyword_stack.len();
        let presumed = self.presumed.take();
        let result = self.preprocess_source_with_provider(source, provider, include_depth);
        self.presumed = presumed;
        let after = self.keyword_set();
        self.keyword_stack.truncate(depth);
        self.keyword_floor = floor;
        self.include_stack.remove(&logical_path);
        self.current_file = previous_file;
        let mut result = result.map_err(|mut error| {
            if error.column.is_none()
                && error.line > 0
                && error.file.as_ref() == Some(&logical_path)
                && let Some(text) = source.lines().nth(error.line - 1)
            {
                error.column = Some(error_column(&error.message, text));
            }
            error
        })?;
        // Markers enter the digested source. Keep the full logical path on
        // the mapped segment for diagnostics, but not in the marker's label:
        // a deck restored from another directory must keep the same identity.
        let label = || {
            logical_path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        };
        if selected != before {
            let dialect = match selected {
                KeywordSet::SystemVerilog2017 => "SystemVerilog",
                KeywordSet::Verilog2005 => "Verilog",
                KeywordSet::VerilogAms => "Verilog-AMS",
            };
            let length = result.source.len();
            result.prepend_source(
                &keyword_marker(selected, &format!("the {dialect} file `{}`", label())),
                &logical_path,
                1,
            );
            if let Some(recorder) = self.recorder.as_deref_mut() {
                recorder.prepended(result.source.len() - length);
            }
        }
        if after != before {
            let line = result
                .segments
                .last()
                .map_or(1, |segment| segment.source_line);
            result.push_source(
                &keyword_marker(before, &format!("the end of `{}`", label())),
                &logical_path,
                line,
            );
        }
        Ok(result)
    }

    fn record_dependency(
        &mut self,
        provider: &dyn SourceProvider,
        document: &SourceDocument,
    ) -> Result<(), PreprocessorError> {
        if let Some(existing) = self.dependency_content.get(&document.logical_path) {
            if existing != &document.source {
                return Err(PreprocessorError::new(
                    format!(
                        "Source provider returned different contents for logical path {}",
                        display_path(&document.logical_path)
                    ),
                    Some(document.logical_path.clone()),
                    0,
                ));
            }
            return Ok(());
        }

        let limits = provider.limits();
        let next_count = self.dependency_documents.len().saturating_add(1);
        if next_count > limits.max_dependencies {
            return Err(PreprocessorError::resource_limit(
                SourceResource::Dependencies,
                next_count,
                limits.max_dependencies,
                Some(document.logical_path.clone()),
                0,
            ));
        }
        let next_bytes = self
            .dependency_source_bytes
            .checked_add(document.source.len())
            .ok_or_else(|| {
                PreprocessorError::new(
                    "Dependency source byte count overflowed",
                    Some(document.logical_path.clone()),
                    0,
                )
            })?;
        if next_bytes > limits.max_total_source_bytes {
            return Err(PreprocessorError::resource_limit(
                SourceResource::TotalSourceBytes,
                next_bytes,
                limits.max_total_source_bytes,
                Some(document.logical_path.clone()),
                0,
            ));
        }

        // Preserve the legacy file API contract: `dependencies()` contains
        // canonical provider paths that callers may watch or stat. Built-in
        // headers have no file-system path and live only in the exact document
        // closure exposed by `dependency_documents()`.
        if document.origin == SourceDocumentOrigin::Provider {
            self.dependencies.insert(document.logical_path.clone());
        }
        self.dependency_content
            .insert(document.logical_path.clone(), document.source.clone());
        self.dependency_documents.push(PreprocessedDependency {
            logical_path: document.logical_path.clone(),
            source: document.source.clone(),
            origin: document.origin,
        });
        self.dependency_source_bytes = next_bytes;
        Ok(())
    }

    /// Preprocess source string
    pub fn preprocess_source(&mut self, source: &str) -> Result<String, PreprocessorError> {
        self.preprocess_source_mapped(source)
            .map(|preprocessed| preprocessed.source)
    }

    /// Preserve the lexical mode in both root discovery and later compilation
    /// of the expanded testbench. Includes and directives restore this set.
    pub(crate) fn preprocess_verilog_testbench(
        &mut self,
        source: &str,
        provider: &dyn SourceProvider,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        use crate::keyword_sets::KeywordSet;
        let set = KeywordSet::Verilog2005;
        self.keyword_stack.push(set);
        let result = self.preprocess_mapped_with_provider(source, provider);
        self.keyword_stack.pop();
        let mut result = result?;
        result.prepend_source(
            &keyword_marker(set, "the Verilog testbench"),
            Path::new("<input>"),
            1,
        );
        Ok(result)
    }

    /// The testbench host has already read and admitted each root. Its
    /// ordered search path covers top-level includes, as for a string input.
    pub(crate) fn preprocess_testbench_roots(
        mut self,
        sources: &[(PathBuf, String)],
        language: crate::ast::SourceLanguage,
        provider: &dyn SourceProvider,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        use crate::keyword_sets::KeywordSet;
        let mut unit = PreprocessedSource::default();
        if language != crate::ast::SourceLanguage::VerilogAms {
            // A 1364 keyword region inside standalone SV selects plain
            // Verilog, just as it would inside a named .sv testbench.
            self.keyword_stack.push(KeywordSet::Verilog2005);
            if language == crate::ast::SourceLanguage::SystemVerilog {
                self.keyword_stack.push(KeywordSet::SystemVerilog2017);
            }
        }
        let mut seen = HashMap::new();
        for (path, text) in sources {
            provider.checkpoint()?;
            if sources.len() > 1
                && let Some(previous) = seen.insert(path, text)
                && previous != text
            {
                return Err(PreprocessorError::new(
                    "Conflicting contents for the same testbench root",
                    Some(path.clone()),
                    0,
                ));
            }
            let expanded = self.preprocess_named_source(provider, path.clone(), text, 0, None)?;
            if unit.source.is_empty() {
                unit = expanded;
            } else {
                unit.append(expanded);
            }
            // Charge repeated occurrences and macro expansion across the
            // whole unit, even if each individual file fits.
            self.ensure_expanded_size(&unit.source, provider)?;
        }
        if !self.keyword_stack.is_empty()
            && let Some((first, _)) = sources.first()
        {
            unit.prepend_source(
                &keyword_marker(self.keyword_set(), "the standalone testbench"),
                first,
                1,
            );
        }
        Ok(unit)
    }

    /// [`Self::preprocess_source`], keeping each expanded line's origin.
    pub(crate) fn preprocess_source_mapped(
        &mut self,
        source: &str,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        self.preprocess_mapped_with_provider(source, &FileSystemSourceProvider)
    }

    pub(crate) fn preprocess_mapped_with_provider(
        &mut self,
        source: &str,
        provider: &dyn SourceProvider,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        // A source with no file is one file of its own: whatever its
        // directives leave on the keyword stack ends with it.
        let (depth, floor, before) = (
            self.keyword_stack.len(),
            self.keyword_floor,
            self.keyword_set(),
        );
        self.keyword_floor = depth;
        let result = self.preprocess_source_with_provider(source, provider, 0);
        self.presumed = None;
        let after = self.keyword_set();
        self.keyword_stack.truncate(depth);
        self.keyword_floor = floor;
        let mut result = result?;
        if after != before {
            let line = result
                .segments
                .last()
                .map_or(1, |segment| segment.source_line);
            result.push_source(
                &keyword_marker(before, "the end of the source"),
                Path::new("<input>"),
                line,
            );
        }
        Ok(result)
    }

    fn preprocess_source_with_provider(
        &mut self,
        source: &str,
        provider: &dyn SourceProvider,
        include_depth: usize,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        let written = source;
        let source = strip_utf8_bom(source);
        // Strip comments first so directives inside comments are inert and
        // trailing comments never leak into directive arguments or macro
        // bodies. Newlines are preserved to keep line numbers stable.
        let bom = written.len() - source.len();
        let mut runs = (self.recorder.is_some()
            || (source.contains('`')
                && (bom != 0
                    || (!source.is_ascii() && source.contains("\r\n"))
                    || source.contains("/*")
                    || source.contains("//"))))
        .then(Vec::new);
        let mut continued_comments = Vec::new();
        let mut nested = Vec::new();
        let source =
            self.strip_comments(source, runs.as_mut(), &mut continued_comments, &mut nested)?;
        if let Some(recorder) = self.recorder.as_deref_mut() {
            recorder.begin(
                self.current_file
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("<input>")),
                written.len() - strip_utf8_bom(written).len(),
                source.clone(),
                runs.take().unwrap(),
            );
        }

        let mut output = PreprocessedSource {
            source: String::with_capacity(source.len()),
            segments: Vec::new(),
            locations: Locations::default(),
        };
        let current_path = self
            .current_file
            .clone()
            .unwrap_or_else(|| PathBuf::from("<input>"));
        let mut lines = source.lines().enumerate().peekable();
        let mut include_index = 0usize;

        let mut levels = Vec::new();
        let mut generated: Option<(usize, String)> = None;
        loop {
            // A macro can emit a directive. Give it the ordinary directive
            // handler, with the invoking file's include path, limits and line.
            let pending = generated.take();
            let Some((line_num, written_line)) = pending
                .as_ref()
                .map(|(at, text)| (*at, text.as_str()))
                .or_else(|| lines.next())
            else {
                break;
            };
            provider.checkpoint()?;
            // Icarus's lexer diagnoses an inner /* only when it reaches
            // simulation source. A skipped conditional or a `define body
            // never reaches it. Replaying any *preceding* same-line
            // conditionals keeps this check off the normal text path.
            if !nested.is_empty()
                && pending.is_none()
                && !written_line.trim_start().starts_with("`define")
            {
                let first = nested.partition_point(|&(line, _)| line < line_num);
                for &(line, offset) in &nested[first..] {
                    if line != line_num {
                        break;
                    }
                    let mut before = levels.clone();
                    // lines() may have trimmed a CR adjacent to the opener.
                    self.inline_conditionals(
                        written_line.get(..offset).unwrap_or(written_line),
                        &mut before,
                        line_num + 1,
                        true,
                    )?;
                    if active(&before) {
                        return Err(PreprocessorError::new(
                            "Possible nested comment in Icarus mode",
                            self.current_file.clone(),
                            line_num + 1,
                        ));
                    }
                }
            }
            // A conditional directive in mid-line (IEEE 1364-2005 clause 19
            // places directives anywhere): the text it leaves out becomes
            // blanks, so every kept character stays in its column.
            let kept = self.inline_conditionals(written_line, &mut levels, line_num + 1, false)?;
            let inline = kept.is_some();
            let line = kept.as_deref().unwrap_or(written_line);
            let trimmed = line.trim();

            // Check if we're in a skipped conditional block
            let include_line = inline || pending.is_some() || active(&levels);
            let mut location_start = output.source.len();

            // Handle directives
            let directive_parts = if trimmed.starts_with('`') {
                let (directive, rest) = Self::split_directive(trimmed);
                if Self::is_known_directive(directive)
                    || (directive == "line"
                        && self.keyword_set() == crate::keyword_sets::KeywordSet::SystemVerilog2017
                        && !self.macros.contains_key(directive))
                {
                    Some((directive, rest))
                } else {
                    None
                }
            } else {
                None
            };

            if include_line
                && let Some(rest) = trimmed.strip_prefix("`pragma")
                && let Some(owner) = protected_envelope(rest, &source)
            {
                return Err(PreprocessorError::new(
                    match owner {
                        Some(owner) => format!(
                            "this source is encrypted for {owner}'s tools (an IEEE 1735 \
                                 protected envelope); RSpice reads Verilog-A only as plain text, \
                                 so ask its supplier for the unencrypted model"
                        ),
                        None => "this source is encrypted (an IEEE 1735 protected envelope); \
                                     RSpice reads Verilog-A only as plain text, so ask its \
                                     supplier for the unencrypted model"
                            .to_owned(),
                    },
                    self.current_file.clone(),
                    line_num + 1,
                ));
            }
            if let Some((directive, rest)) = directive_parts {
                match directive {
                    "line" => {
                        if include_line {
                            let operand = self.expand_macros_at(
                                rest,
                                line_num + 1,
                                provider.limits().max_expanded_bytes,
                            )?;
                            let directive = line::Directive::parse(&operand, line_num + 2)
                                .ok_or_else(|| {
                                    PreprocessorError::new(
                                        "expected `line NUMBER \"FILE\" LEVEL with level 0, 1 or 2",
                                        self.current_file.clone(),
                                        line_num + 1,
                                    )
                                })?;
                            self.presumed = Some(directive);
                            // Remapped call sites affect artifacts even where the
                            // design never expands `__FILE__ or `__LINE__.
                            output.push_source(
                                &format!("// `line {operand}"),
                                &current_path,
                                line_num + 1,
                            );
                        }
                        output.push_source("\n", &current_path, line_num + 1);
                        location_start = output.source.len();
                    }
                    "include" => {
                        let current_include_index = include_index;
                        include_index = include_index.saturating_add(1);
                        if include_line {
                            // Expand the operand before recording the dependency
                            // or asking the source provider to resolve it.
                            let expanded;
                            let rest = if rest.starts_with('`') {
                                expanded = self.expand_macros_at(
                                    rest,
                                    line_num + 1,
                                    provider.limits().max_expanded_bytes,
                                )?;
                                expanded.as_str()
                            } else {
                                rest
                            };
                            let included = self.handle_include(
                                provider,
                                rest,
                                line_num + 1,
                                include_depth,
                                current_include_index,
                            )?;
                            if let Some(recorder) = self.recorder.as_deref_mut() {
                                recorder.included(
                                    line_num,
                                    include_operand(rest),
                                    output.source.len(),
                                );
                            }
                            output.append(included);
                            location_start = output.source.len();
                        } else if let Some(recorder) = self.recorder.as_deref_mut() {
                            recorder.inactive(line_num);
                        }
                        output.push_source("\n", &current_path, line_num + 1);
                    }
                    "define" => {
                        let mut full_define = String::new();
                        let mut part = rest;
                        let mut index = line_num;
                        loop {
                            let visible = part.trim_end().strip_suffix('\\');
                            let continued = visible.is_some()
                                || continued_comments.binary_search(&index).is_ok();
                            if include_line {
                                full_define.push_str(visible.unwrap_or(part));
                            } else if let Some(recorder) = self.recorder.as_deref_mut() {
                                recorder.inactive(index);
                            }
                            output.push_source("\n", &current_path, index + 1);
                            if !continued {
                                break;
                            }
                            let Some(next) = lines.next() else {
                                break;
                            };
                            (index, part) = next;
                            if include_line {
                                full_define.push(' ');
                            }
                        }
                        if include_line {
                            match self.handle_define(&full_define, line_num + 1) {
                                Ok(()) => self.record_define(line, rest, line_num),
                                // A reading reads on past a definition
                                // still being written.
                                Err(_) if self.recorder.is_some() => {}
                                Err(error) => return Err(error),
                            }
                        }
                    }
                    "begin_keywords" | "end_keywords" => {
                        // Section 22.14's version specifier is the directive's
                        // next token, so line ends and comments, which are
                        // blank by now, may stand between the two.
                        let mut operand = rest;
                        let mut operand_lines = 0;
                        if include_line && directive == "begin_keywords" && rest.trim().is_empty() {
                            let mut blank = 0;
                            for (_, next) in lines.clone() {
                                if next.trim().is_empty() {
                                    blank += 1;
                                    continue;
                                }
                                if next.trim_start().starts_with('"') {
                                    operand = next;
                                    operand_lines = blank + 1;
                                }
                                break;
                            }
                        }
                        if include_line {
                            let marker =
                                self.keyword_directive(directive, operand, line_num + 1)?;
                            if let Some(marker) = marker {
                                output.push_source(&marker, &current_path, line_num + 1);
                            }
                        }
                        output.push_source("\n", &current_path, line_num + 1);
                        for _ in 0..operand_lines {
                            if let Some((skipped, _)) = lines.next() {
                                output.push_source("\n", &current_path, skipped + 1);
                            }
                        }
                    }
                    "undef" => {
                        if include_line {
                            let name = rest.trim();
                            let defined = self.is_defined(name);
                            if let Some(recorder) = self.recorder.as_deref_mut() {
                                let name = macro_name(name);
                                recorder.directive_use(
                                    line_num,
                                    column_in(line, name),
                                    name,
                                    defined,
                                );
                                if !VAMS_MACROS.contains(&name) {
                                    recorder.undefine(name);
                                }
                            }
                            // VAMS §10.4 protects the predefines from source directives.
                            if !VAMS_MACROS.contains(&name) {
                                self.undefine(name);
                            }
                        } else if let Some(recorder) = self.recorder.as_deref_mut() {
                            recorder.inactive(line_num);
                        }
                        output.push_source("\n", &current_path, line_num + 1);
                    }
                    "ifdef" | "ifndef" | "else" | "elsif" | "endif" => {
                        let name = macro_name(rest.trim_start());
                        let defined = self.is_defined(name);
                        if let Some(recorder) = self.recorder.as_deref_mut() {
                            // The directive itself is left out with the
                            // text around it, not with the text it guards.
                            let around = if matches!(directive, "ifdef" | "ifndef") {
                                &levels[..]
                            } else {
                                &levels[..levels.len().saturating_sub(1)]
                            };
                            if !active(around) {
                                recorder.inactive(line_num);
                            } else if matches!(directive, "ifdef" | "ifndef" | "elsif") {
                                recorder.directive_use(
                                    line_num,
                                    column_in(line, name),
                                    name,
                                    defined,
                                );
                            }
                        }
                        self.apply_conditional(directive, rest.trim(), &mut levels, line_num + 1)?;
                        output.push_source("\n", &current_path, line_num + 1);
                    }
                    "timescale" | "resetall" => {
                        if include_line {
                            let timing = if directive == "resetall" {
                                if !rest.trim().is_empty() {
                                    return Err(PreprocessorError::new(
                                        "`resetall takes no operands",
                                        self.current_file.clone(),
                                        line_num + 1,
                                    ));
                                }
                                // A reset removes the directive, exposing any
                                // SV compilation-unit time declarations.
                                None
                            } else {
                                let expanded = self.expand_macros_at(
                                    rest.trim(),
                                    line_num + 1,
                                    provider.limits().max_expanded_bytes,
                                )?;
                                Some(
                                    crate::time_scale::ModuleTimeScale::parse(&expanded).map_err(
                                        |message| {
                                            PreprocessorError::new(
                                                message,
                                                self.current_file.clone(),
                                                line_num + 1,
                                            )
                                        },
                                    )?,
                                )
                            };
                            // Retain stream position through nested includes. Parser
                            // state applies it to subsequent module declarations.
                            let marker = match timing {
                                Some(timing) => format!(
                                    "__rspice_timescale ({}, {});",
                                    timing.unit_exponent(),
                                    timing.precision_exponent()
                                ),
                                None => "__rspice_timescale ();".into(),
                            };
                            output.push_source(&marker, &current_path, line_num + 1);
                            if directive == "resetall" {
                                output.push_source(&format!("__rspice_default_nettype (wire); __rspice_default_discipline (); __rspice_default_transition ({}); __rspice_nounconnected_drive;", crate::semantic::SemanticAnalyzer::SIMULATOR_DEFAULT_TRANSITION), &current_path, line_num + 1);
                            }
                        }
                        output.push_source("\n", &current_path, line_num + 1);
                    }
                    "default_nettype" => {
                        if include_line {
                            // Comments and newlines may separate this directive
                            // from the token naming the default net type.
                            let mut rest = rest;
                            while rest.trim().is_empty() {
                                let Some((skipped, next)) = lines.next() else {
                                    break;
                                };
                                output.push_source("\n", &current_path, skipped);
                                rest = next;
                            }
                            let operand = self.expand_macros_at(
                                rest.trim(),
                                line_num + 1,
                                provider.limits().max_expanded_bytes,
                            )?;
                            let operand = operand.trim();
                            if operand != "none"
                                && crate::ast::DigitalNetKind::implicit_type(operand).is_none()
                            {
                                return Err(PreprocessorError::new(
                                    format!(
                                        "unsupported `default_nettype {operand}`; expected a net type or none"
                                    ),
                                    self.current_file.clone(),
                                    line_num + 1,
                                ));
                            }
                            output.push_source(
                                &format!("__rspice_default_nettype ({operand});"),
                                &current_path,
                                line_num + 1,
                            );
                        }
                        output.push_source("\n", &current_path, line_num + 1);
                    }
                    "default_transition" => {
                        if include_line {
                            if rest.trim().is_empty() {
                                return Err(PreprocessorError::new(
                                    "`default_transition` requires a constant expression",
                                    self.current_file.clone(),
                                    line_num + 1,
                                ));
                            }
                            let expanded = self.expand_macros_at(
                                rest.trim(),
                                line_num + 1,
                                provider.limits().max_expanded_bytes,
                            )?;
                            let retained = format!("__rspice_default_transition ({expanded});");
                            output.push_source(&retained, &current_path, line_num + 1);
                        }
                        output.push_source("\n", &current_path, line_num + 1);
                    }
                    "default_discipline" => {
                        // Verilog-AMS LRM 2.4 section 10.2. Retained as a
                        // synthetic statement for the same reason
                        // `default_transition` is: section 10.2 scopes the
                        // directive to "the text stream following" it, and a
                        // preprocessor that consumed it would lose the
                        // position that scope is measured from.
                        if include_line {
                            let operand = self.expand_macros_at(
                                rest.trim(),
                                line_num + 1,
                                provider.limits().max_expanded_bytes,
                            )?;
                            let operand = operand.trim();
                            let retained = format!("__rspice_default_discipline ({operand});");
                            output.push_source(&retained, &current_path, line_num + 1);
                        }
                        output.push_source("\n", &current_path, line_num + 1);
                    }
                    _ => unreachable!("is_known_directive() filtered the directive set"),
                }
                if !include_line
                    && matches!(
                        directive,
                        "timescale"
                            | "line"
                            | "resetall"
                            | "default_nettype"
                            | "default_transition"
                            | "default_discipline"
                            | "begin_keywords"
                            | "end_keywords"
                    )
                    && let Some(recorder) = self.recorder.as_deref_mut()
                {
                    recorder.inactive(line_num);
                }
            } else if include_line && self.leaves_line_to_parser(trimmed) {
                // A directive the parser reads past or refuses by name; its
                // operand is not code, so nothing on the line is expanded.
                if let Some(recorder) = self.recorder.as_deref_mut() {
                    recorder.line(reading::RecordedLine {
                        line: line_num,
                        output: output.source.len(),
                        logical: line.to_owned(),
                        expanded_len: line.len(),
                        pieces: Some(vec![reading::LinePiece::Verbatim {
                            expanded: 0..line.len(),
                            logical: 0,
                        }]),
                        stand_ins: Vec::new(),
                    });
                }
                output.push_source(line, &current_path, line_num + 1);
                output.push_source("\n", &current_path, line_num + 1);
            } else if include_line {
                // Regular line (possibly starting with a macro invocation).
                // Expand macros inline so that `define/`undef ordering is
                // honored. A function-like invocation may span multiple
                // lines, so pull lines until its parentheses balance.
                let mut origins = origins::Trace::default();
                let mut logical = line.to_string();
                while self.invocation_needs_more_input(&logical) {
                    match lines.next() {
                        Some((_, next_line)) => {
                            logical.push('\n');
                            origins.next_line(
                                logical.len(),
                                next_line.as_ptr() as usize - written_line.as_ptr() as usize,
                            );
                            logical.push_str(next_line);
                        }
                        None => break,
                    }
                }

                let expanded = if self.recorder.is_some() {
                    self.read_line(
                        &mut logical,
                        line_num,
                        provider.limits().max_expanded_bytes,
                        output.source.len(),
                        &mut levels,
                    )
                } else {
                    // Every backtick name left on the line must be a macro: an
                    // undefined one used to stay in the text, where the parser
                    // dropped it at file scope and misreported it elsewhere.
                    if let Some((offset, name)) = self.first_undefined_macro(&logical) {
                        return Err(self.undefined_macro_error(
                            &logical,
                            offset,
                            name,
                            line_num + 1,
                        ));
                    }
                    self.expand_macros_traced(
                        &logical,
                        line_num + 1,
                        provider.limits().max_expanded_bytes,
                        None,
                        Some(&mut origins),
                        Some(&mut levels),
                    )?
                };

                if self.generated_directive(&expanded) {
                    generated = Some((line_num, expanded));
                    continue;
                }

                // Preserve the overall line count even if the expansion
                // swallowed embedded newlines from a multi-line invocation.
                let consumed_newlines = logical.matches('\n').count();
                let emitted_newlines = expanded.matches('\n').count();
                let first = output.segments.len();
                output.push_source(&expanded, &current_path, line_num + 1);
                if let Some(runs) = &runs {
                    origins.restore_comments(
                        written,
                        bom,
                        runs,
                        written_line.as_ptr() as usize - source.as_ptr() as usize,
                        logical.len(),
                    );
                }
                origins.attach(&logical, &mut output.segments[first..]);
                output.push_source("\n", &current_path, line_num + 1 + emitted_newlines);
                for _ in emitted_newlines..consumed_newlines {
                    output.push_source("\n", &current_path, line_num + 1);
                }
            } else {
                // Skipped line - preserve line count
                output.push_source("\n", &current_path, line_num + 1);
                if let Some(recorder) = self.recorder.as_deref_mut() {
                    recorder.inactive(line_num);
                }
            }

            if let Some(presumed) = &self.presumed {
                output
                    .locations
                    .record(location_start..output.source.len(), presumed);
            }
            self.ensure_expanded_size(&output.source, provider)?;
        }

        // Check for unclosed conditionals
        if let Some(open) = levels.last()
            && self.recorder.is_none()
        {
            return Err(PreprocessorError::new(
                format!("Unclosed conditional ({} `endif missing)", levels.len()),
                self.current_file.clone(),
                open.line,
            ));
        }

        self.ensure_expanded_size(&output.source, provider)?;
        if let Some(recorder) = self.recorder.as_deref_mut() {
            recorder.end();
        }

        Ok(output)
    }

    fn ensure_expanded_size(
        &self,
        output: &str,
        provider: &dyn SourceProvider,
    ) -> Result<(), PreprocessorError> {
        self.check_expanded_bytes(output.len(), provider)
    }

    fn check_expanded_bytes(
        &self,
        bytes: usize,
        provider: &dyn SourceProvider,
    ) -> Result<(), PreprocessorError> {
        let limit = provider.limits().max_expanded_bytes;
        if bytes > limit {
            return Err(PreprocessorError::resource_limit(
                SourceResource::ExpandedBytes,
                bytes,
                limit,
                self.current_file.clone(),
                0,
            ));
        }
        Ok(())
    }

    /// Directive names processed by the preprocessor itself. Anything else
    /// starting with a backtick is a macro invocation, one of the directives
    /// the parser reads ([`IGNORED_DIRECTIVES`] and [`DRIVE_DIRECTIVES`]), or
    /// an error.
    fn is_known_directive(name: &str) -> bool {
        KNOWN_DIRECTIVES.contains(&name)
    }

    /// Whether `name` is a directive the preprocessor leaves in the text for
    /// the parser: one it ignores with a warning, or one of the pair that
    /// pulls unconnected input ports, which the parser applies to the modules
    /// that follow.
    fn is_parser_directive(name: &str) -> bool {
        IGNORED_DIRECTIVES.contains(&name) || DRIVE_DIRECTIVES.contains(&name)
    }

    /// Whether `trimmed` opens with a parser directive that no macro shadows.
    fn leaves_line_to_parser(&self, trimmed: &str) -> bool {
        trimmed.strip_prefix('`').is_some_and(|rest| {
            let name = macro_name(rest);
            Self::is_parser_directive(name) && !self.macros.contains_key(name)
        })
    }

    /// Conditional directives are consumed during the rescan. Other
    /// directives and their operands go through the source-line handler.
    fn generated_directive(&self, line: &str) -> bool {
        let trimmed = line.trim_start();
        trimmed.starts_with('`')
            && self.keyword_set() == crate::keyword_sets::KeywordSet::SystemVerilog2017
            && (Self::is_known_directive(Self::split_directive(trimmed).0)
                || self.leaves_line_to_parser(trimmed))
    }

    /// The first unsupported backtick token in source text, outside strings.
    /// A doubled backtick joins tokens in a macro definition, while its use
    /// to stringify a macro directly in an expression is a dialect extension.
    fn first_undefined_macro<'t>(&self, text: &'t str) -> Option<(usize, &'t str)> {
        let mut chars = TextCursor { text, at: 0 };
        while let Some((offset, name)) = chars.invocation_or_join(true) {
            if let Some(definition) = self.macros.get(name) {
                // The argument may end up in an inactive branch of a
                // generated directive. Check it only if it is substituted.
                if self.keyword_set() == crate::keyword_sets::KeywordSet::SystemVerilog2017 {
                    if definition.opens_conditional {
                        break;
                    }
                    if definition.function_like {
                        chars.at = invocation_end(text, chars.at).unwrap_or(text.len());
                    }
                }
            } else if !PREDEFINED_MACROS.contains(&name) {
                return Some((offset, name));
            }
        }
        None
    }

    /// Apply one conditional directive with its operand (the macro name of
    /// `` `ifdef ``, `` `ifndef `` and `` `elsif ``) to the conditional stack.
    fn apply_conditional(
        &self,
        directive: &str,
        operand: &str,
        levels: &mut Vec<Conditional>,
        line: usize,
    ) -> Result<(), PreprocessorError> {
        let error = |message| PreprocessorError::new(message, self.current_file.clone(), line);
        if matches!(directive, "ifdef" | "ifndef" | "elsif") && operand.is_empty() {
            return Err(error(format!("`{directive} requires a macro name")));
        }
        match directive {
            "ifdef" | "ifndef" => {
                let holds = self.is_defined(operand) == (directive == "ifdef");
                levels.push(Conditional {
                    active: active(levels) && holds,
                    taken: holds,
                    saw_else: false,
                    line,
                });
                return Ok(());
            }
            _ if levels.is_empty() => {
                return Err(error(format!(
                    "`{directive} without matching `ifdef/`ifndef"
                )));
            }
            "endif" => {
                levels.pop();
                return Ok(());
            }
            _ => {}
        }
        let (level, parents) = levels.split_last_mut().expect("checked above");
        if level.saw_else {
            return Err(error(format!("`{directive} after `else")));
        }
        level.saw_else = directive == "else";
        let holds = level.saw_else || self.is_defined(operand);
        level.active = active(parents) && !level.taken && holds;
        level.taken |= holds;
        Ok(())
    }

    /// A line with a conditional directive that does not stand alone on it,
    /// after the directives are applied: the text they leave out, and the
    /// directives themselves, become blanks of the same width. `None` for a
    /// line with no conditional directive, or one alone on its line, which
    /// the line-by-line reading handles, and for a `` `define ``, whose body
    /// is not read here.
    fn inline_conditionals(
        &self,
        line: &str,
        levels: &mut Vec<Conditional>,
        line_num: usize,
        generated: bool,
    ) -> Result<Option<String>, PreprocessorError> {
        if !line.contains('`')
            || !(line.contains("`if") || line.contains("`el") || line.contains("`endif"))
            || line.trim_start().starts_with("`define")
        {
            return Ok(None);
        }
        // Each conditional outside a string: where it starts, its name, and
        // where it and its operand end.
        let mut kept = None;
        let mut from = 0;
        let mut chars = TextCursor { text: line, at: 0 };
        while let Some((at, directive)) = chars.invocation() {
            if matches!(directive, "ifdef" | "ifndef" | "elsif") {
                chars.skip_whitespace();
                chars.at += macro_name(&line[chars.at..]).len();
            } else if !matches!(directive, "else" | "endif") {
                if active(levels)
                    && self.keyword_set() == crate::keyword_sets::KeywordSet::SystemVerilog2017
                    && self
                        .macros
                        .get(directive)
                        .is_some_and(|m| m.opens_conditional)
                {
                    break;
                }
                continue;
            }
            let end = chars.at;
            if !generated && line[..at].trim().is_empty() && line[end..].trim().is_empty() {
                return Ok(None);
            }
            // Preserve all byte offsets, including newlines in a multi-line actual.
            let bytes = kept.get_or_insert_with(|| line.as_bytes().to_vec());
            let start = if active(levels) { at } else { from };
            blank_text(&mut bytes[start..end]);
            let operand = line[at + 1 + directive.len()..end].trim();
            self.apply_conditional(directive, operand, levels, line_num)?;
            from = end;
        }
        let Some(mut kept) = kept else {
            return Ok(None);
        };
        if !active(levels) {
            blank_text(&mut kept[from..]);
        }
        Ok(Some(
            String::from_utf8(kept).expect("whole tokens were blanked"),
        ))
    }

    /// The refusal of the undefined `` `name `` at byte `offset` of `text`,
    /// whose first line is source line `first_line`.
    fn undefined_macro_error(
        &self,
        text: &str,
        offset: usize,
        name: &str,
        first_line: usize,
    ) -> PreprocessorError {
        let line_start = text[..offset].rfind('\n').map_or(0, |newline| newline + 1);
        let opens_line = text[..offset].trim().is_empty();
        let invoked = text[offset + 1 + name.len()..].starts_with('(');
        // Text that opens its line and takes no arguments may be a directive.
        let directive_position = opens_line && !invoked;
        let directive = closest_name(
            name,
            KNOWN_DIRECTIVES
                .iter()
                .chain(&IGNORED_DIRECTIVES)
                .chain(&DRIVE_DIRECTIVES)
                .copied(),
        )
        .filter(|_| directive_position);
        let message = if name == "`" {
            "double-backtick stringification outside a macro definition is unsupported. \
             Use a quoted string or macro quotes in a `define body."
                .to_owned()
        } else if matches!(name, "protect" | "endprotect") {
            format!(
                "legacy `{name} directives are unsupported. \
                 Provide plain-text source without protection markers."
            )
        } else if Self::is_known_directive(name) || Self::is_parser_directive(name) {
            format!(
                "compiler directive `{name} must begin its line; only `ifdef, `ifndef, \
                 `elsif, `else and `endif may stand in mid-line"
            )
        } else if let Some(directive) = directive {
            format!("unknown compiler directive `{name} (did you mean `{directive}?)")
        } else {
            let what = if directive_position {
                "unknown compiler directive or undefined macro"
            } else {
                "undefined macro"
            };
            match closest_name(name, self.macros.keys().map(String::as_str)) {
                Some(defined) => format!("{what} `{name} (did you mean `{defined}?)"),
                None => format!("{what} `{name}"),
            }
        };
        let mut error = PreprocessorError::new(
            message,
            self.current_file.clone(),
            first_line + text[..offset].matches('\n').count(),
        );
        error.column = Some(text[line_start..offset].chars().count() + 1);
        error
    }

    /// Remove comments while preserving line structure and string literals.
    /// With `runs`, note each stretch of the result copied from `source`.
    fn strip_comments(
        &self,
        source: &str,
        mut runs: Option<&mut Vec<reading::CopiedRun>>,
        continued_comments: &mut Vec<usize>,
        nested: &mut Vec<(usize, usize)>,
    ) -> Result<String, PreprocessorError> {
        let mut out = String::with_capacity(source.len());
        let mut chars = source.char_indices().peekable();
        let mut line = 1usize;
        let mut line_start = 0usize;
        let mut in_string = false;
        // A backslash inside a comment can still continue a macro definition.
        // Record those line ends without leaking a backslash into ordinary code.
        let mut comment_end = |line: usize, at: usize| {
            if source[..at]
                .trim_end_matches([' ', '\t', '\r'])
                .ends_with('\\')
            {
                continued_comments.push(line - 1);
            }
        };
        let mut copy = |out: &mut String, at: usize, ch: char| {
            if let Some(runs) = runs.as_deref_mut() {
                reading::note_copy(runs, out.len(), at, ch.len_utf8());
            }
            out.push(ch);
        };

        while let Some((at, ch)) = chars.next() {
            if ch == '\n' {
                line += 1;
                copy(&mut out, at, ch);
                line_start = out.len();
                in_string = false; // strings do not span raw newlines
                continue;
            }

            if in_string {
                copy(&mut out, at, ch);
                if ch == '\\' {
                    if let Some(&(next_at, next)) = chars.peek() {
                        copy(&mut out, next_at, next);
                        chars.next();
                        if next == '\n' {
                            line += 1;
                            line_start = out.len();
                        }
                    }
                } else if ch == '"' {
                    in_string = false;
                }
                continue;
            }

            match ch {
                '\\' if self.icarus_extensions => {
                    // Slashes in an escaped identifier are ordinary characters.
                    copy(&mut out, at, ch);
                    while let Some(&(next_at, next)) = chars.peek() {
                        if next.is_whitespace() {
                            break;
                        }
                        chars.next();
                        copy(&mut out, next_at, next);
                    }
                }
                '"' => {
                    in_string = true;
                    copy(&mut out, at, ch);
                }
                '/' => match chars.peek().map(|&(_, next)| next) {
                    Some('/') => {
                        // Line comment: drop to end of line (newline kept by outer loop)
                        while let Some(&(next_at, next)) = chars.peek() {
                            if next == '\n' {
                                comment_end(line, next_at);
                                break;
                            }
                            chars.next();
                        }
                    }
                    Some('*') => {
                        let start_line = line;
                        chars.next(); // consume '*'
                        let mut prev = '\0';
                        let mut closed = false;
                        let mut saw_inner = false;
                        for (next_at, next) in chars.by_ref() {
                            if next == '\n' {
                                comment_end(line, next_at);
                                line += 1;
                                copy(&mut out, next_at, '\n');
                                line_start = out.len();
                            }
                            if prev == '*' && next == '/' {
                                closed = true;
                                break;
                            }
                            if self.icarus_extensions && !saw_inner && prev == '/' && next == '*' {
                                saw_inner = true;
                                nested.push((line - 1, out.len() - line_start));
                            }
                            prev = next;
                        }
                        if !closed {
                            return Err(PreprocessorError::new(
                                "Unterminated block comment",
                                self.current_file.clone(),
                                start_line,
                            ));
                        }
                        out.push(' ');
                    }
                    _ => copy(&mut out, at, ch),
                },
                _ => copy(&mut out, at, ch),
            }
        }

        Ok(out)
    }

    fn mask_expanded_comments(
        &self,
        text: String,
        line: usize,
    ) -> Result<String, PreprocessorError> {
        let mut runs = Vec::new();
        self.strip_comments(&text, Some(&mut runs), &mut Vec::new(), &mut Vec::new())
            .map_err(|mut error| {
                error.line += line.saturating_sub(1);
                error
            })?;
        let mut bytes = text.into_bytes();
        let mut from = 0;
        for run in runs {
            blank_text(&mut bytes[from..run.original]);
            from = run.original + run.len;
        }
        blank_text(&mut bytes[from..]);
        Ok(String::from_utf8(bytes).expect("whole comments were blanked"))
    }

    /// A function-like invocation can continue before or inside its argument list.
    fn invocation_needs_more_input(&self, text: &str) -> bool {
        let mut chars = TextCursor { text, at: 0 };
        while let Some((_, name)) = chars.invocation() {
            let Some(definition) = self.macros.get(name) else {
                continue;
            };
            if definition.function_like {
                let Some(end) = invocation_end(text, chars.at) else {
                    return true;
                };
                chars.at = end;
            }
            if definition.opens_conditional
                && self.keyword_set() == crate::keyword_sets::KeywordSet::SystemVerilog2017
            {
                break;
            }
        }
        false
    }

    /// Split a directive line into directive name and rest
    fn split_directive(line: &str) -> (&str, &str) {
        let line = &line[1..]; // Skip the backtick
        if let Some(space_pos) = line.find(|c: char| c.is_whitespace()) {
            (&line[..space_pos], line[space_pos..].trim())
        } else {
            (line, "")
        }
    }

    /// Handle `include directive
    fn handle_include(
        &mut self,
        provider: &dyn SourceProvider,
        rest: &str,
        line_num: usize,
        include_depth: usize,
        include_index: usize,
    ) -> Result<PreprocessedSource, PreprocessorError> {
        let rest = rest.trim();

        // Parse filename from "file" or <file>, tolerating trailing text
        // (comments are already stripped, but be robust to stray tokens).
        let filename = if let Some(stripped) = rest.strip_prefix('"') {
            match stripped.find('"') {
                Some(end) => &stripped[..end],
                None => {
                    return Err(PreprocessorError::new(
                        format!("Unterminated include filename: {}", rest),
                        self.current_file.clone(),
                        line_num,
                    ));
                }
            }
        } else if let Some(stripped) = rest.strip_prefix('<') {
            match stripped.find('>') {
                Some(end) => &stripped[..end],
                None => {
                    return Err(PreprocessorError::new(
                        format!("Unterminated include filename: {}", rest),
                        self.current_file.clone(),
                        line_num,
                    ));
                }
            }
        } else {
            return Err(PreprocessorError::new(
                format!("Invalid include syntax: {}", rest),
                self.current_file.clone(),
                line_num,
            ));
        };

        // The discipline header declares Verilog-AMS natures and disciplines,
        // whose words are names under the SystemVerilog keywords, so read
        // there it would only misparse.
        if self.keyword_set() == crate::keyword_sets::KeywordSet::SystemVerilog2017
            && Path::new(filename).file_name() == Some(std::ffi::OsStr::new("disciplines.vams"))
        {
            return Err(PreprocessorError::new(
                format!(
                    "`include \"{filename}\" in SystemVerilog text: its natures and disciplines \
                     are Verilog-AMS, which the IEEE 1800-2017 keywords do not read; include it \
                     from the `.vams` file that declares the analog module"
                ),
                self.current_file.clone(),
                line_num,
            ));
        }

        // Resolve through the caller-selected provider. There is deliberately
        // no file-system fallback here: virtual compilation must remain sealed
        // to its exact source bundle.
        // Depth zero is the standalone unit. Naming one of its roots must
        // not give its parent priority over -I or preceding source roots.
        let relative_to = self.current_file.as_deref().filter(|_| include_depth != 0);
        if let Some(document) =
            provider.resolve_include(relative_to, &self.include_paths, filename)?
        {
            if let Some(including_path) = self.current_file.clone() {
                self.include_graph.push(PreprocessedInclude {
                    including_path,
                    requested_path: filename.to_owned(),
                    include_index,
                    included_path: document.logical_path.clone(),
                });
            }
            return self.preprocess_document(provider, document, include_depth.saturating_add(1));
        }

        if let Some((logical_path, source)) = crate::stdlib::builtin_include_document(filename) {
            if let Some(including_path) = self.current_file.clone() {
                self.include_graph.push(PreprocessedInclude {
                    including_path,
                    requested_path: filename.to_owned(),
                    include_index,
                    included_path: PathBuf::from(logical_path),
                });
            }
            return self.preprocess_document(
                provider,
                SourceDocument {
                    logical_path: PathBuf::from(logical_path),
                    source: source.to_owned(),
                    origin: SourceDocumentOrigin::BuiltIn,
                },
                include_depth.saturating_add(1),
            );
        }

        // Recover the active chain from the latest edge entering each
        // document. Successful lookups require no extra path tracking.
        let mut chain = Vec::new();
        let mut searched = Vec::new();
        if let Some(mut current) = self.current_file.as_deref() {
            if let Some(parent) = relative_to
                .and_then(Path::parent)
                .filter(|path| !path.as_os_str().is_empty())
            {
                searched.push(display_path(parent));
            }
            chain.push(display_path(current));
            for edge in self.include_graph.iter().rev() {
                if chain.len() == self.include_stack.len() {
                    break;
                }
                if edge.included_path == current
                    && self.include_stack.contains(&edge.including_path)
                {
                    current = &edge.including_path;
                    chain.push(display_path(current));
                }
            }
            chain.reverse();
        }
        chain.push(filename.to_owned());
        searched.extend(provider.diagnostic_include_paths(&self.include_paths));
        searched.push("built-in headers".to_owned());
        Err(PreprocessorError::new(
            format!(
                "Include file not found: {filename}\nInclude chain: {}\nSearched: {}",
                chain.join(" -> "),
                searched.join(", ")
            ),
            self.current_file.clone(),
            line_num,
        ))
    }

    /// Handle `define directive
    fn handle_define(&mut self, rest: &str, line_num: usize) -> Result<(), PreprocessorError> {
        let rest = rest.trim();

        // The macro name is the leading identifier.
        let name = macro_name(rest);
        if name.is_empty() {
            return Err(PreprocessorError::new(
                format!("Invalid macro definition: {}", rest),
                self.current_file.clone(),
                line_num,
            ));
        }
        if name.starts_with("__VAMS_") {
            return Err(PreprocessorError::new(
                format!("macro name {name} is reserved for Verilog-AMS"),
                self.current_file.clone(),
                line_num,
            ));
        }
        let after_name = &rest[name.len()..];
        let mut defaults = Vec::new();

        // A macro is function-like only when '(' immediately follows the
        // name (LRM 10.2). `define X (expr) defines a simple macro whose
        // body happens to start with a parenthesis.
        if let Some(after_paren) = after_name.strip_prefix('(') {
            let Some(close_paren) = after_paren.find(')') else {
                return Err(PreprocessorError::new(
                    format!("Unterminated macro parameter list for `{}", name),
                    self.current_file.clone(),
                    line_num,
                ));
            };

            let params_str = after_paren[..close_paren].trim();
            let (params, body): (Vec<String>, &str) = if self.keyword_set()
                == crate::keyword_sets::KeywordSet::SystemVerilog2017
                && params_str.contains('=')
            {
                // The first ')' may belong to a nested call in a default.
                // Defaults use the same delimiter rules as actuals (IEEE 1800-2017 22.5).
                let mut cursor = TextCursor {
                    text: after_paren,
                    at: 0,
                };
                let fields = Self::parse_macro_args(&mut cursor).map_err(|error| {
                    PreprocessorError::new(
                        format!("Malformed parameters for macro `{name}: {error}"),
                        self.current_file.clone(),
                        line_num,
                    )
                })?;
                let params = fields
                    .into_iter()
                    .enumerate()
                    .map(|(index, field)| {
                        if let Some((formal, value)) = field.split_once('=') {
                            defaults.push((index, Box::<str>::from(value.trim())));
                            formal.trim().to_owned()
                        } else {
                            field.to_owned()
                        }
                    })
                    .collect();
                (params, after_paren[cursor.at..].trim())
            } else {
                let params = params_str
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|_| !params_str.is_empty())
                    .collect();
                (params, after_paren[close_paren + 1..].trim())
            };

            let mut seen = HashSet::new();
            for param in &params {
                let valid = !param.is_empty()
                    && param
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && macro_name(param) == param
                    && seen.insert(param);
                if !valid {
                    return Err(PreprocessorError::new(
                        format!("Invalid macro parameter '{}' for `{}", param, name),
                        self.current_file.clone(),
                        line_num,
                    ));
                }
            }

            self.define(name, MacroDef::with_params(params, body));
        } else {
            let body = after_name.trim();
            self.define(name, MacroDef::simple(body));
        }
        if let Some(definition) = self.macros.get_mut(name) {
            definition.function_like = after_name.starts_with('(');
            definition.defaults = defaults.into_boxed_slice();
            definition.site = Some(std::sync::Arc::new(origins::Definition {
                path: self
                    .current_file
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("<input>")),
                line: line_num,
                name: name.to_owned(),
            }));
        }

        Ok(())
    }

    /// Note the `` `define `` just taken, written on zero-based `line_num`
    /// as `line`, whose operand is `rest`, for a reading.
    fn record_define(&mut self, line: &str, rest: &str, line_num: usize) {
        let Some(recorder) = self.recorder.as_deref_mut() else {
            return;
        };
        let rest = rest.trim_start();
        let name = macro_name(rest);
        if let Some(definition) = self.macros.get(name) {
            recorder.define(
                line_num,
                column_in(line, rest),
                name,
                definition.def.params.clone(),
                definition.def.body.clone(),
            );
        }
    }

    /// A line of code as a reading takes it, from zero-based `line_num` on,
    /// its expansion to start at `output_at`: its macro uses noted, an
    /// undefined one left out, and the expansion traced to its pieces. A
    /// line that does not expand is read as blank.
    fn read_line(
        &mut self,
        logical: &mut String,
        line_num: usize,
        max_expanded_bytes: usize,
        output_at: usize,
        levels: &mut Vec<Conditional>,
    ) -> String {
        if let Some(recorder) = self.recorder.as_deref_mut() {
            let macros = &self.macros;
            recorder.uses_in(line_num, logical, |name| {
                macros.contains_key(name) || PREDEFINED_MACROS.contains(&name)
            });
        }
        // A use of a macro nothing defines reads as nothing where a
        // statement or a declaration could start, and as a number inside an
        // expression, so the code around it still reads.
        let mut stand_ins = Vec::new();
        while let Some((offset, name)) = self.first_undefined_macro(logical) {
            let end = invocation_end(logical, offset + 1 + name.len()).unwrap_or(logical.len());
            stand_ins.push(offset..end);
            let in_expression = logical[..offset].trim_end().ends_with([
                '=', '(', ',', '+', '-', '*', '/', '<', '>', '!', '?', ':', '&', '|', '^', '~',
                '%', '[',
            ]);
            let mut stand_in = " ".repeat(end - offset);
            if in_expression {
                stand_in.replace_range(0..1, "1");
            }
            logical.replace_range(offset..end, &stand_in);
        }
        let mut trace = reading::ExpansionTrace::default();
        let Ok(expanded) = self.expand_macros_traced(
            logical,
            line_num + 1,
            max_expanded_bytes,
            Some(&mut trace),
            None,
            Some(levels),
        ) else {
            return String::new();
        };
        if self.generated_directive(&expanded) {
            // The directive handler records what it emits. The instruction
            // itself occupies no bytes in the parser's input.
            return expanded;
        }
        let pieces = trace.pieces(logical, &expanded);
        if let Some(recorder) = self.recorder.as_deref_mut() {
            recorder.line(reading::RecordedLine {
                line: line_num,
                output: output_at,
                logical: logical.clone(),
                expanded_len: expanded.len(),
                pieces,
                stand_ins,
            });
        }
        expanded
    }

    /// Expand macros in text, reporting errors at the given line number
    fn expand_macros_at(
        &self,
        line: &str,
        line_num: usize,
        max_expanded_bytes: usize,
    ) -> Result<String, PreprocessorError> {
        self.expand_macros_traced(line, line_num, max_expanded_bytes, None, None, None)
    }

    /// [`Self::expand_macros_at`], following each macro use of `line`
    /// through every pass into `trace`, when one is given.
    fn expand_macros_traced(
        &self,
        line: &str,
        line_num: usize,
        max_expanded_bytes: usize,
        mut trace: Option<&mut reading::ExpansionTrace>,
        mut origins: Option<&mut origins::Trace>,
        mut levels: Option<&mut Vec<Conditional>>,
    ) -> Result<String, PreprocessorError> {
        // Each pass expands one level of nesting, so this bounds how deeply
        // invocations may nest (`F(`F(...)) or a chain of bodies).
        const MAX_EXPANSION_DEPTH: usize = 1024;

        if line.len() > max_expanded_bytes {
            return Err(self.macro_expansion_limit_error(max_expanded_bytes, line_num));
        }
        let mut result = line.to_string();
        let mut edits = Vec::new();
        let mut cycle = None;
        for depth in 0..MAX_EXPANSION_DEPTH {
            if !result.contains('`') {
                return Ok(result);
            }
            edits.clear();
            if let Some(o) = origins.as_deref_mut() {
                o.begin();
            }
            let Some(mut expanded) = self.expand_macros_single_pass(
                &result,
                line,
                max_expanded_bytes,
                line_num,
                trace.is_some().then_some(&mut edits),
                origins.as_deref_mut(),
            )?
            else {
                return Ok(finish_macro_quotes(result, trace, origins));
            };
            // IEEE 1800-2017 22.5.1. Rescan the substituted text, including
            // directives and comments made by token pasting, before looking
            // up any names in branches that may have been discarded.
            let mut selected = false;
            if self.keyword_set() == crate::keyword_sets::KeywordSet::SystemVerilog2017 {
                if expanded.contains("/*") || expanded.contains("//") {
                    expanded = self.mask_expanded_comments(expanded, line_num)?;
                }
                if let Some(levels) = levels.as_deref_mut() {
                    if let Some(kept) =
                        self.inline_conditionals(&expanded, levels, line_num, true)?
                    {
                        expanded = kept;
                        selected = true;
                    }
                    if self.generated_directive(&expanded) {
                        return Ok(expanded);
                    }
                }
            }
            // An invocation that reproduces itself is recursive, even when
            // it leaves the line unchanged.
            if expanded == result {
                break;
            }
            // One body can produce several calls back to itself. Only follow
            // calls that remain active in the current pass. An invocation
            // inside an unused argument can disappear at the next level.
            if depth > 0
                && expanded.len() > result.len()
                && expanded.contains('`')
                && let Some(path) =
                    self.macro_cycle(if selected { &expanded } else { &result }, true)
            {
                cycle = Some(path);
                break;
            }
            if let Some(trace) = trace.as_deref_mut() {
                trace.pass(&edits);
            }
            result = expanded;
        }
        if invoked_macro_names(&result).next().is_none() {
            return Ok(finish_macro_quotes(result, trace, origins));
        }

        let message = match cycle.or_else(|| self.macro_cycle(line, false)) {
            Some(cycle) => format!(
                "recursive macro `{} ({}): its expansion never ends",
                cycle[0],
                cycle
                    .iter()
                    .map(|name| format!("`{name}"))
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ),
            None => format!(
                "macro invocations nest more than {MAX_EXPANSION_DEPTH} levels deep; this \
                 preprocessor expands at most that many"
            ),
        };
        Err(PreprocessorError::new(
            message,
            self.current_file.clone(),
            line_num,
        ))
    }

    /// A cycle of macro definitions reachable from the invocations in
    /// `text`, as the names along it with the first repeated at the end.
    fn macro_cycle(&self, text: &str, direct_only: bool) -> Option<Vec<String>> {
        // Traverse on the heap. A chain can be much longer than the depth
        // limit, and diagnosing it must not use a stack frame per macro.
        // A default can recursively call the same macro, yet `F() whose
        // default is `F(1) terminates. Track which defaults are active.
        let mut open = HashMap::<(&str, Vec<&str>), usize>::new();
        let mut done = HashSet::new();
        let mut stack = vec![(("", Vec::<&str>::new()), TextCursor { text, at: 0 }, 0)];
        while let Some((parent, cursor, next)) = stack.last_mut() {
            let Some((_, name)) = cursor.invocation() else {
                if let Some(text) = parent.1.get(*next) {
                    *cursor = TextCursor { text, at: 0 };
                    *next += 1;
                    continue;
                }
                open.remove(parent);
                done.insert(stack.pop()?.0);
                continue;
            };
            let Some(definition) = self.macros.get(name) else {
                continue;
            };
            if direct_only
                && (cursor.text[cursor.at..].starts_with("``")
                    || *next == 0
                        && self
                            .macros
                            .get(parent.0)
                            .is_some_and(|m| m.def.params.iter().any(|p| p == name)))
            {
                continue;
            }
            let mut defaults = Vec::new();
            if !definition.defaults.is_empty() {
                let mut call = TextCursor {
                    text: cursor.text,
                    at: cursor.at,
                };
                call.skip_whitespace();
                if call.next()? != '(' {
                    continue;
                }
                let args = Self::parse_macro_args(&mut call).ok()?;
                for (index, value) in &definition.defaults {
                    if args.get(*index).is_none_or(|s| s.is_empty())
                        && value.contains('`')
                        && self.substitutes_directly(definition, *index)
                    {
                        defaults.push(value.as_ref());
                    }
                }
                if direct_only {
                    cursor.at = call.at;
                }
            } else if direct_only && definition.function_like {
                cursor.at = invocation_end(cursor.text, cursor.at)?;
            }
            let key = (name, defaults);
            if let Some(&start) = open.get(&key) {
                let mut path: Vec<_> = stack[start..]
                    .iter()
                    .map(|((name, _), _, _)| name.to_string())
                    .collect();
                path.push(name.to_string());
                return Some(path);
            }
            if !done.contains(&key) {
                open.insert(key.clone(), stack.len());
                stack.push((
                    key,
                    TextCursor {
                        text: &definition.def.body,
                        at: 0,
                    },
                    0,
                ));
            }
        }
        None
    }

    // A default passed to another call might be discarded by that call.
    // Only unconditional substitutions prove recursion in a growing line.
    fn substitutes_directly(&self, definition: &DefinedMacro, index: usize) -> bool {
        let text = &definition.def.body;
        let mut cursor = TextCursor { text, at: 0 };
        let mut start = 0;
        let used_in = |range: std::ops::Range<usize>| {
            definition
                .substitutions
                .iter()
                .any(|sub| sub.argument == Some(index) && range.contains(&sub.span.start))
        };
        while let Some((at, name)) = cursor.invocation() {
            if self.macros.get(name).is_some_and(|m| m.function_like) {
                if used_in(start..at) {
                    return true;
                }
                cursor.at = invocation_end(text, cursor.at).unwrap_or(text.len());
                start = cursor.at;
            }
        }
        used_in(start..text.len())
    }

    /// Whether a predefined `` `__FILE__ `` expansion embedded a path in this
    /// compilation unit, making emitted code sensitive to source relocation.
    pub fn expanded_file_name(&self) -> bool {
        self.expanded_file_name
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The value of a predefined macro the source has not defined itself:
    /// IEEE 1800-2017 section 22.13 `` `__FILE__ `` (the current source file
    /// as a string literal) and `` `__LINE__ `` (the line of the use).
    fn predefined_macro(&self, name: &str, line_num: usize) -> Option<String> {
        match name {
            "__FILE__" => {
                self.expanded_file_name
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                let path = self
                    .presumed
                    .as_ref()
                    .map(|location| location.file.as_path())
                    .or(self.current_file.as_deref())
                    .map(display_path)
                    .unwrap_or_default();
                Some(format!(
                    "\"{}\"",
                    path.replace('\\', "\\\\").replace('"', "\\\"")
                ))
            }
            "__LINE__" => Some(
                self.presumed
                    .as_ref()
                    .map_or(line_num, |p| p.line(line_num))
                    .to_string(),
            ),
            _ => None,
        }
    }

    /// One level of expansion, or None if no invocations remain. Copy
    /// untouched ranges verbatim and append each substitution directly to
    /// the bounded output. A reading also needs the ranges each use covers.
    fn expand_macros_single_pass(
        &self,
        line: &str,
        original: &str,
        max_expanded_bytes: usize,
        line_num: usize,
        mut edits: Option<&mut Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>>,
        mut origins: Option<&mut origins::Trace>,
    ) -> Result<Option<String>, PreprocessorError> {
        let mut result = String::new();
        let mut chars = TextCursor { text: line, at: 0 };
        let mut copied = 0;
        let limit = |()| self.macro_expansion_limit_error(max_expanded_bytes, line_num);

        while let Some((written, name)) = chars.invocation() {
            push_str_bounded(&mut result, &line[copied..written], max_expanded_bytes)
                .map_err(limit)?;
            let before = result.len();
            let mut rescan = false;
            if let Some(definition) = self.macros.get(name) {
                rescan = definition.opens_conditional
                    && self.keyword_set() == crate::keyword_sets::KeywordSet::SystemVerilog2017;
                let arity = definition.def.params.len();
                let args = if !definition.function_like {
                    Vec::new()
                } else {
                    chars.skip_whitespace();
                    if chars.next() != Some('(') {
                        return Err(PreprocessorError::new(
                            format!(
                                "Macro `{name} expects {arity} argument(s) but none were supplied"
                            ),
                            self.current_file.clone(),
                            line_num,
                        ));
                    }
                    let mut args = Self::parse_macro_args(&mut chars).map_err(|error| {
                        PreprocessorError::new(
                            format!("Malformed arguments for macro `{name}: {error}"),
                            self.current_file.clone(),
                            line_num,
                        )
                    })?;
                    if arity == 0 && args.as_slice() == [""] {
                        args.clear();
                    }
                    let supplied = args.len();
                    for (index, default) in &definition.defaults {
                        if *index == args.len() {
                            args.push(default);
                        } else if let Some(actual) = args.get_mut(*index)
                            && actual.is_empty()
                        {
                            *actual = default;
                        }
                    }
                    if args.len() != arity {
                        return Err(PreprocessorError::new(
                            format!("Macro `{name} expects {arity} argument(s), got {supplied}"),
                            self.current_file.clone(),
                            line_num,
                        ));
                    }
                    args
                };
                definition
                    .def
                    .append_to(
                        &definition.substitutions,
                        &args,
                        &mut result,
                        max_expanded_bytes,
                    )
                    .map_err(limit)?;
                if let Some(trace) = origins.as_deref_mut() {
                    trace.edit(
                        written..chars.at,
                        before..result.len(),
                        Some((definition, line, &args)),
                    );
                }
            } else if let Some(value) = self.predefined_macro(name, line_num) {
                push_str_bounded(&mut result, &value, max_expanded_bytes).map_err(limit)?;
                if let Some(trace) = origins.as_deref_mut() {
                    trace.edit(written..chars.at, before..result.len(), None);
                }
            } else {
                // An actual deferred until branch selection can point into
                // a later line of the call. Keep its exact written location.
                if let Some(offset) = origins
                    .as_deref()
                    .and_then(|trace| trace.copied_offset(written))
                    && original
                        .get(offset + 1..)
                        .is_some_and(|s| s.starts_with(name))
                {
                    return Err(self.undefined_macro_error(original, offset, name, line_num));
                }
                return Err(PreprocessorError::new(
                    format!("undefined macro `{name}"),
                    self.current_file.clone(),
                    line_num,
                ));
            }
            copied = chars.at;
            if let Some(edits) = edits.as_deref_mut() {
                edits.push((written..copied, before..result.len()));
            }
            if rescan {
                break;
            }
        }
        if copied == 0 {
            return Ok(None);
        }
        push_str_bounded(&mut result, &line[copied..], max_expanded_bytes).map_err(limit)?;
        Ok(Some(result))
    }

    fn macro_expansion_limit_error(
        &self,
        max_expanded_bytes: usize,
        line_num: usize,
    ) -> PreprocessorError {
        PreprocessorError::resource_limit(
            SourceResource::ExpandedBytes,
            max_expanded_bytes.saturating_add(1),
            max_expanded_bytes,
            self.current_file.clone(),
            line_num,
        )
    }

    /// Borrow actual argument text from the current pass, including nested
    /// invocations. Only top-level commas separate arguments.
    fn parse_macro_args<'a>(
        chars: &mut TextCursor<'a>,
    ) -> Result<Vec<&'a str>, MacroArgumentParseError> {
        let mut args = Vec::new();
        let mut start = chars.at;
        let mut delimiters = vec![MacroArgumentDelimiter::Invocation];
        let mut in_string = false;

        while let Some(ch) = chars.next() {
            if in_string {
                if ch == '\\' {
                    chars.next();
                } else if ch == '"' {
                    in_string = false;
                }
                continue;
            }
            match ch {
                '"' => in_string = true,
                '\\' => chars.skip_escaped_identifier(),
                '(' => delimiters.push(MacroArgumentDelimiter::Parenthesis),
                '{' => delimiters.push(MacroArgumentDelimiter::Brace),
                '[' => delimiters.push(MacroArgumentDelimiter::Bracket),
                ')' | '}' | ']' => {
                    let Some(open) = delimiters.pop() else {
                        return Err(MacroArgumentParseError::UnmatchedClosing(ch));
                    };
                    if open.closing() != ch {
                        if open == MacroArgumentDelimiter::Invocation {
                            return Err(MacroArgumentParseError::UnmatchedClosing(ch));
                        }
                        return Err(MacroArgumentParseError::MismatchedClosing { found: ch, open });
                    }
                    if open == MacroArgumentDelimiter::Invocation {
                        args.push(chars.text[start..chars.at - 1].trim());
                        return Ok(args);
                    }
                }
                ',' if delimiters.as_slice() == [MacroArgumentDelimiter::Invocation] => {
                    args.push(chars.text[start..chars.at - 1].trim());
                    start = chars.at;
                }
                _ => {}
            }
        }

        if in_string {
            return Err(MacroArgumentParseError::UnterminatedString);
        }
        match delimiters.last().copied() {
            Some(MacroArgumentDelimiter::Invocation) => {
                Err(MacroArgumentParseError::MissingInvocationClose)
            }
            Some(open) => Err(MacroArgumentParseError::Unclosed(open)),
            None => Err(MacroArgumentParseError::MissingInvocationClose),
        }
    }
}

fn strip_utf8_bom(source: &str) -> &str {
    source.strip_prefix('\u{feff}').unwrap_or(source)
}

fn blank_text(text: &mut [u8]) {
    for byte in text {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
}

/// A place in a text the expansion reads from: the character there, and how
/// many bytes in it is.
struct TextCursor<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> TextCursor<'a> {
    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn skip_whitespace(&mut self) {
        self.at = self.text.len() - self.text[self.at..].trim_start().len();
    }

    fn skip_escaped_identifier(&mut self) {
        self.at += self.text[self.at..]
            .find(|c: char| c.is_whitespace() || c == '`')
            .unwrap_or(self.text.len() - self.at);
    }

    /// Read text operators and macro uses outside literal strings. When
    /// compiling a definition, also return each whole identifier that could
    /// be a formal, including one used to construct another macro name.
    fn macro_token(&mut self, words: bool) -> Option<(usize, &'a str)> {
        while let Some(ch) = self.next() {
            let start = self.at - ch.len_utf8();
            match ch {
                '"' => {
                    while let Some(c) = self.next() {
                        match c {
                            '\\' => {
                                self.next();
                            }
                            '"' => break,
                            _ => {}
                        }
                    }
                    continue;
                }
                '\\' => {
                    // Escaped identifier. Leave a following text operator
                    // visible (e.g. a newline escape before a macro quote).
                    self.skip_escaped_identifier();
                    continue;
                }
                '`' => {
                    let tail = &self.text[self.at..];
                    if tail.starts_with(['`', '"']) {
                        self.at += 1;
                    } else if tail.starts_with("\\`\"") {
                        self.at += 3;
                    } else if words {
                        continue;
                    } else {
                        let name = macro_name(tail);
                        if name.is_empty() {
                            continue;
                        }
                        self.at += name.len();
                    }
                }
                c if words && (c.is_ascii_alphanumeric() || matches!(c, '_' | '$')) => {
                    self.at = start + macro_name(&self.text[start..]).len();
                }
                _ => continue,
            }
            return Some((start, &self.text[start..self.at]));
        }
        None
    }

    fn invocation(&mut self) -> Option<(usize, &'a str)> {
        self.invocation_or_join(false)
    }

    fn invocation_or_join(&mut self, report_join: bool) -> Option<(usize, &'a str)> {
        if self.at == 0 && !self.text.contains('`') {
            return None;
        }
        while let Some((start, token)) = self.macro_token(false) {
            if !matches!(token, "`\"" | "`\\`\"") && (report_join || token != "``") {
                return Some((start, &token[1..]));
            }
        }
        None
    }
}

impl Iterator for TextCursor<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.at += next.len_utf8();
        Some(next)
    }
}

/// Where `part`, a slice of `line`, starts in it; the line's end for text
/// from elsewhere (an empty operand).
fn column_in(line: &str, part: &str) -> usize {
    (part.as_ptr() as usize)
        .checked_sub(line.as_ptr() as usize)
        .filter(|&column| column <= line.len())
        .unwrap_or(line.len())
}

/// The name an `` `include `` operand gives, without its quotes or angle
/// brackets.
fn include_operand(rest: &str) -> &str {
    let rest = rest.trim();
    let inner = rest.strip_prefix(['"', '<']).unwrap_or(rest);
    inner.split(['"', '>']).next().unwrap_or(inner)
}

/// End of an invocation, or `None` if the argument list may continue on the
/// next line. Only a definition needs an opening parenthesis without a gap.
fn invocation_end(text: &str, name_end: usize) -> Option<usize> {
    let mut chars = TextCursor { text, at: name_end };
    chars.skip_whitespace();
    if chars.next()? != '(' {
        return Some(name_end);
    }
    let mut depth = 1usize;
    let mut in_string = false;
    while let Some(ch) = chars.next() {
        match ch {
            '"' => in_string = !in_string,
            '\\' if in_string => {
                chars.next();
            }
            '\\' => chars.skip_escaped_identifier(),
            '(' if !in_string => depth += 1,
            ')' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    return Some(chars.at);
                }
            }
            _ => {}
        }
    }
    None
}

/// Macros every source has without defining them (see
/// `Preprocessor::predefined_macro`).
const PREDEFINED_MACROS: [&str; 2] = ["__FILE__", "__LINE__"];

const VAMS_MACROS: [&str; 2] = ["__VAMS_ENABLE__", "__VAMS_COMPACT_MODELING__"];

/// The directives the preprocessor processes itself.
pub(crate) const KNOWN_DIRECTIVES: [&str; 15] = [
    "begin_keywords",
    "end_keywords",
    "include",
    "define",
    "undef",
    "ifdef",
    "ifndef",
    "else",
    "elsif",
    "endif",
    "timescale",
    "resetall",
    "default_nettype",
    "default_transition",
    "default_discipline",
];

/// Whether a `` `pragma `` whose text after the name is `rest` opens an IEEE
/// 1735 protected envelope, and if so the key owner `source` names for it.
fn protected_envelope(rest: &str, source: &str) -> Option<Option<String>> {
    let mut words = rest.split_whitespace();
    if words.next() != Some("protect")
        || !words.any(|word| matches!(word, "begin_protected" | "key_block" | "data_block"))
    {
        return None;
    }
    let owner = source.lines().find_map(|line| {
        let (_, value) = line.split_once("key_keyowner")?;
        let value = value.trim_start().strip_prefix('=')?.trim();
        let value = value
            .split(',')
            .next()?
            .trim()
            .trim_matches('"')
            .trim_end_matches('.');
        (!value.is_empty()).then(|| value.to_owned())
    });
    Some(owner)
}

/// IEEE 1364-2005 clause 19 directives that change nothing an analog model
/// computes: cell marking, the line-number remapping of `` `line `` (which
/// only moves where diagnostics point), the implementation pragmas section
/// 19.10 says an unrecognized tool shall ignore. The preprocessor leaves each
/// in the text and the parser reads past it with a warning.
pub(crate) const IGNORED_DIRECTIVES: [&str; 4] = ["celldefine", "endcelldefine", "line", "pragma"];

/// Section 19.9's pair, which pulls the unconnected input ports of the
/// modules that follow and restores the floating default. The preprocessor
/// leaves both in the text for the parser to apply.
const DRIVE_DIRECTIVES: [&str; 2] = ["unconnected_drive", "nounconnected_drive"];

/// The marker that tells the lexer `set` is in force from here; `cause` says
/// what changed it, for the refusal of a change inside a design element.
fn keyword_marker(set: crate::keyword_sets::KeywordSet, cause: &str) -> String {
    let cause = cause.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "`{} \"{}\" \"{cause}\"",
        crate::keyword_sets::KEYWORD_MARKER,
        set.specifier()
    )
}

/// The macro or directive name at the start of `text`, which follows its
/// backtick; empty when no name does.
fn macro_name(text: &str) -> &str {
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(text.len());
    &text[..end]
}

/// The names `text` invokes with a backtick, outside string literals.
fn invoked_macro_names(text: &str) -> impl Iterator<Item = &str> {
    let mut chars = TextCursor { text, at: 0 };
    std::iter::from_fn(move || chars.invocation().map(|(_, name)| name))
}

/// The candidate closest to `name` in edit distance (a transposition counts as
/// one edit), if it is close enough to be a likely misspelling. The engine
/// uses it too, to suggest a loaded module for a misspelled master.
pub fn closest_name<'a>(
    name: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let allowed = if name.chars().count() <= 3 { 1 } else { 2 };
    candidates
        .into_iter()
        .filter(|candidate| *candidate != name)
        .map(|candidate| (edit_distance(name, candidate), candidate))
        .filter(|(distance, _)| *distance <= allowed)
        .min()
        .map(|(_, candidate)| candidate)
}

/// Optimal-string-alignment distance between `a` and `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut rows = vec![vec![0_usize; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let substitution = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (rows[i - 1][j] + 1)
                .min(rows[i][j - 1] + 1)
                .min(rows[i - 1][j - 1] + substitution);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[a.len()][b.len()]
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn pp(source: &str) -> String {
        Preprocessor::new()
            .preprocess_source(source)
            .expect("preprocessing failed")
    }

    /// A conditional directive may stand anywhere on a line (IEEE 1364-2005
    /// clause 19); the text it leaves out becomes blanks, so the kept text
    /// keeps its columns.
    #[test]
    fn a_conditional_directive_in_mid_line_selects_its_text() {
        let mut preprocessor = Preprocessor::new();
        preprocessor.define("A", MacroDef::simple(""));
        let out = preprocessor
            .preprocess_source("x = `ifdef A 1 `else 2 `endif;\ny = `ifndef A 3 `endif 4;\n")
            .unwrap();
        let lines: Vec<_> = out.lines().collect();
        let words = |line: &str| {
            line.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(words(lines[0]), ["x", "=", "1", ";"]);
        assert_eq!(lines[0].find('1'), Some(13));
        assert_eq!(words(lines[1]), ["y", "=", "4;"]);
    }

    #[test]
    fn simple_macro_expansion() {
        let out = pp("`define TWO 2\nx = `TWO;\n");
        assert!(out.contains("x = 2;"), "got: {out}");
    }

    #[test]
    fn define_with_space_before_paren_is_simple_macro() {
        // `define GMIN (1e-12) must define a simple macro whose body is
        // "(1e-12)", not a function-like macro with a bogus parameter.
        let out = pp("`define GMIN (1e-12)\ng = `GMIN;\n");
        assert!(out.contains("g = (1e-12);"), "got: {out}");
    }

    #[test]
    fn empty_formals_require_and_consume_empty_parentheses() {
        let out = pp("`define F() 3\n`define OBJ f\n`F() `F (/*empty*/) `OBJ()\n");
        assert_eq!(out.trim(), "3 3 f()");
        assert_eq!(pp("`define F() 3\n`F(\n)\n").trim(), "3");
        assert_eq!(pp("`define F(x) (x)\n`F()\n").trim(), "()");
        for call in ["`F", "`F(1)", "`F(,)"] {
            let source = format!("`define F() 3\n{call}\n");
            assert!(
                Preprocessor::new().preprocess_source(&source).is_err(),
                "{call}"
            );
        }
        for formals in ["x,x", "x,,y", ",x", "x,"] {
            let source = format!("`define F({formals}) 3\n");
            assert!(
                Preprocessor::new().preprocess_source(&source).is_err(),
                "{formals}"
            );
        }
    }

    #[test]
    fn function_like_macro() {
        let out = pp("`define MAX(a,b) ((a)>(b)?(a):(b))\nm = `MAX(x, y+1);\n");
        assert!(out.contains("m = ((x)>(y+1)?(x):(y+1));"), "got: {out}");
    }

    #[test]
    fn arguments_are_substituted_simultaneously_even_across_nested_calls() {
        let out = pp("`define SUB(a,b) ((a)-(b))\n\
            `define OUTER(a,b) `SUB (a,b)\n\
            `SUB(b,7) `SUB(b,a) `OUTER(`SUB(b,1),`SUB(7,a))\n");
        assert_eq!(out.trim(), "((b)-(7)) ((b)-(a)) ((((b)-(1)))-(((7)-(a))))");
    }

    #[test]
    fn literal_strings_identifiers_and_macro_quotes_have_distinct_rules() {
        let out = pp(r#"`define VALUE 42
`define SHOW(x) "x \"x\" `VALUE x``x" `"x=`VALUE`" x``_suffix
`SHOW(b)
`define QUOTE(x) `"x`"
`QUOTE(`VALUE)
`define KEEP(x,y) x y
`KEEP("y``x `VALUE", 9)
`define ID$1(x,x$y) x x$y $x prefix$x x$tail \x x
`ID$1(a,b)
"#);
        let lines: Vec<_> = out.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(
            lines,
            [
                r#""x \"x\" `VALUE x``x" "b=42" b_suffix"#,
                r#""42""#,
                r#""y``x `VALUE" 9"#,
                r#"a b $x prefix$x x$tail \x a"#,
            ]
        );
    }

    #[test]
    fn whitespace_before_invocation_arguments_includes_comments_and_newlines() {
        let out = pp("`define ID(x) (x)\na=`ID \t/* comment */ (3);\n\
            b=`ID // comment\n\n  (\n 4);\nc=`__LINE__;\n");
        assert_eq!(out, "\na=(3);\nb=(4);\n\n\n\nc=7;\n");
    }

    #[test]
    fn nested_expansion_checks_the_byte_budget_as_it_writes() {
        let mut pp = Preprocessor::new();
        pp.preprocess_source("`define D(x) x x\n").unwrap();
        let line = "x=`D(`D(abcd));";
        let expanded = "x=abcd abcd abcd abcd;";
        assert_eq!(
            pp.expand_macros_at(line, 8, expanded.len()).unwrap(),
            expanded
        );
        let error = pp
            .expand_macros_at(line, 8, expanded.len() - 1)
            .unwrap_err();
        assert_eq!(error.line, 8);
        let budget = error.resource_limit.unwrap();
        assert_eq!(budget.resource, SourceResource::ExpandedBytes);
        assert_eq!(budget.limit, expanded.len() - 1);
    }

    #[test]
    fn function_like_macro_preserves_nested_delimiter_commas() {
        let out = pp("`define PAIR(a,b) first=a; second=b\n\
             `PAIR({f(1, 2), [3, {4, 5}]}, table[{6, 7}, g(8, 9)]);\n");
        assert!(
            out.contains("first={f(1, 2), [3, {4, 5}]}; second=table[{6, 7}, g(8, 9)];"),
            "got: {out}"
        );
    }

    #[test]
    fn function_like_macro_quoted_delimiters_commas_and_escapes_are_literal() {
        let out = pp(r#"`define KEEP(x) x
value = `KEEP("a, \"quoted\", {braces}, [brackets], (parentheses)");
"#);
        assert!(
            out.contains(r#"value = "a, \"quoted\", {braces}, [brackets], (parentheses)";"#),
            "got: {out}"
        );
    }

    #[test]
    fn multiline_balanced_array_arguments_expand_atomically() {
        let out = pp("`define PAIR(a,b) first=a; second=b\n\
             `PAIR({1.0,\n 2.0}, table[3,\n 4]);\n");
        let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            normalized.contains("first={1.0, 2.0}; second=table[3, 4];"),
            "got: {out}"
        );
    }

    #[test]
    fn malformed_macro_argument_delimiters_fail_closed() {
        let cases = [
            ("value = `KEEP(1});\n", "unmatched closing delimiter '}'"),
            ("value = `KEEP(1]);\n", "unmatched closing delimiter ']'"),
            ("value = `KEEP({1]);\n", "closes '{' with ']'; expected '}'"),
            ("value = `KEEP([1});\n", "closes '[' with '}'; expected ']'"),
            (
                "value = `KEEP({1, 2\n",
                "unclosed delimiter '{'; expected '}'",
            ),
            (
                "value = `KEEP([1, 2\n",
                "unclosed delimiter '['; expected ']'",
            ),
        ];

        for (invocation, expected) in cases {
            let source = format!("`define KEEP(x) x\n{invocation}");
            let error = Preprocessor::new()
                .preprocess_source(&source)
                .expect_err("malformed delimiters must not be expanded");
            assert_eq!(error.line, 2, "wrong source line for {invocation:?}");
            assert!(
                error.message.contains(expected),
                "unexpected diagnostic for {invocation:?}: {error}"
            );
        }
    }

    #[test]
    fn malformed_unused_macro_argument_cannot_disappear() {
        let error = Preprocessor::new()
            .preprocess_source("`define FIRST(used,unused) used\nvalue = `FIRST(1, {2]);\n")
            .expect_err("an invalid unused argument must still be parsed");
        assert_eq!(error.line, 2);
        assert!(
            error.message.contains("closes '{' with ']'; expected '}'"),
            "unexpected diagnostic: {error}"
        );
    }

    #[test]
    fn unterminated_macro_invocations_report_the_invocation_line() {
        let cases = [
            ("value = `KEEP(1\n", "missing its closing ')'"),
            (
                "value = `KEEP(\"unterminated\n",
                "unterminated string literal",
            ),
        ];
        for (invocation, expected) in cases {
            let source = format!("`define KEEP(x) x\n{invocation}");
            let error = Preprocessor::new()
                .preprocess_source(&source)
                .expect_err("unterminated invocation must fail");
            assert_eq!(error.line, 2, "wrong source line for {invocation:?}");
            assert!(
                error.message.contains(expected),
                "unexpected diagnostic for {invocation:?}: {error}"
            );
        }
    }

    #[test]
    fn missing_and_wrong_macro_arity_report_the_invocation_line() {
        let missing = Preprocessor::new()
            .preprocess_source("`define KEEP(x) x\nvalue = `KEEP;\n")
            .expect_err("missing argument list must fail");
        assert_eq!(missing.line, 2);
        assert!(missing.message.contains("none were supplied"));

        let wrong = Preprocessor::new()
            .preprocess_source("`define PAIR(a,b) a+b\nvalue = `PAIR(1);\n")
            .expect_err("wrong argument count must fail");
        assert_eq!(wrong.line, 2);
        assert!(wrong.message.contains("expects 2 argument(s), got 1"));
    }

    /// An undefined macro or an unknown directive is refused where it is
    /// written, in every position.
    ///
    /// Before, the name stayed in the text: at file scope the parser dropped
    /// it with the rest of its line, so `` `inculde `` and `` `defnie `` compiled
    /// clean into a different model, and elsewhere it surfaced as "Invalid
    /// expression" or "Unsupported module item".
    #[test]
    fn undefined_macros_and_unknown_directives_are_refused_at_their_column() {
        for (source, line, column, message) in [
            (
                "module m `protect ();",
                1,
                10,
                "legacy `protect directives are unsupported",
            ),
            ("x = ``NAME;", 1, 5, "double-backtick stringification"),
            ("`define K 4\n`undef K\ny=`K;", 3, 3, "undefined macro `K"),
            (
                "`inculde \"opts.vams\"\n",
                1,
                1,
                "unknown compiler directive `inculde (did you mean `include?)",
            ),
            (
                "`define R 1\n`defnie R_SCALE 2\n",
                2,
                1,
                "unknown compiler directive `defnie (did you mean `define?)",
            ),
            (
                "`MAKE_MODULE(foo)\nmodule m; endmodule\n",
                1,
                1,
                "undefined macro `MAKE_MODULE",
            ),
            (
                "module m;\n  `MPRoz(R, 1k)\nendmodule\n",
                2,
                3,
                "undefined macro `MPRoz",
            ),
            (
                "analog begin\n    `INIT_STUFF\nend\n",
                2,
                5,
                "unknown compiler directive or undefined macro `INIT_STUFF",
            ),
            (
                "`define SCALE 2\nx = V(p) * `SCAEL;\n",
                2,
                12,
                "undefined macro `SCAEL (did you mean `SCALE?)",
            ),
            (
                "`define F(a) (a)\nx = `F(\n  `G);\n",
                3,
                3,
                "undefined macro `G",
            ),
        ] {
            let error = Preprocessor::new()
                .preprocess_source(source)
                .expect_err(source);
            assert_eq!(
                (error.line, error.column),
                (line, Some(column)),
                "{source:?}: {error}"
            );
            assert!(error.message.starts_with(message), "{source:?}: {error}");
        }

        // A name a macro body brings in is refused on the invoking line.
        let error = Preprocessor::new()
            .preprocess_source("`define A `B\nx = `A;\n")
            .expect_err("`B is undefined");
        assert_eq!((error.line, error.column), (2, None));
        assert_eq!(error.message, "undefined macro `B");

        // Text in a branch that is not taken is not examined.
        pp("`ifdef NOPE\n`inculde \"x\"\nx = `UNDEFINED;\n`endif\n");
    }

    /// The IEEE 1364 directives that change nothing an analog model computes
    /// reach the parser as written, operand and all, for it to read past with
    /// a warning, and the `` `unconnected_drive `` pair reaches it to apply.
    #[test]
    fn ignorable_directives_pass_to_the_parser_unexpanded() {
        let source = "`celldefine\n`pragma tool option `UNDEFINED\n`line 3 \"a.v\" 0\n\
                      `nounconnected_drive\n`unconnected_drive pull1\n`endcelldefine\n";
        assert_eq!(pp(source), source);
    }

    /// `` `begin_keywords `` and `` `end_keywords `` are the preprocessor's
    /// (IEEE 1800-2017 section 22.14). A 1364 specifier keeps the Verilog-AMS
    /// set, so neither leaves anything, and a change of set leaves one marker
    /// on the directive's own line, so no line moves.
    #[test]
    fn keyword_directives_leave_a_marker_where_the_set_changes() {
        assert_eq!(
            pp("`begin_keywords \"1364-2005\"\n`end_keywords\nx\n"),
            "\n\nx\n"
        );
        assert_eq!(
            pp("`begin_keywords \"1800-2017\"\nmodule\n`end_keywords\n"),
            "`__rspice_keywords \"1800-2017\" \"`begin_keywords \\\"1800-2017\\\"\"\nmodule\n\
             `__rspice_keywords \"1364-2005\" \"`end_keywords\"\n"
        );
        // A region left open ends with its source.
        assert_eq!(
            pp("`begin_keywords \"1800-2017\"\nm\n"),
            "`__rspice_keywords \"1800-2017\" \"`begin_keywords \\\"1800-2017\\\"\"\nm\n\
             `__rspice_keywords \"1364-2005\" \"the end of the source\""
        );
        let refusal = |source: &str| {
            Preprocessor::new()
                .preprocess_source(source)
                .expect_err("refused")
                .message
        };
        assert!(refusal("`end_keywords\n").contains("no `begin_keywords in this file"));
        assert!(refusal("`begin_keywords \"1800-2012\"\n").contains("does not carry"));
        assert!(refusal("`begin_keywords \"1364-2008\"\n").contains("names no keyword set"));
        assert!(refusal("`begin_keywords 1800-2017\n").contains("in quotes"));
    }

    /// The version specifier is the directive's next token (IEEE 1800-2017
    /// section 22.14), so comments and line ends may stand between the two,
    /// as Icarus's `br_gh782e` writes them, and every line stays where it was.
    #[test]
    fn a_keyword_specifier_may_follow_comments_and_line_ends() {
        assert_eq!(
            pp(
                "/* a */ `begin_keywords /* b */ // c\n/* d */ \"1364-2005\" // e\nm\n`end_keywords\n"
            ),
            "\n\nm\n\n"
        );
        assert_eq!(
            pp("`begin_keywords/*\n c */\n\"1800-2017\"\nmodule\n`end_keywords\n"),
            "`__rspice_keywords \"1800-2017\" \"`begin_keywords \\\"1800-2017\\\"\"\n\n\nmodule\n\
             `__rspice_keywords \"1364-2005\" \"`end_keywords\"\n"
        );
    }

    #[test]
    fn directive_inside_block_comment_is_ignored() {
        let out = pp("/*\n`define HIDDEN 1\n*/\n`ifdef HIDDEN\nbad\n`endif\nok\n");
        assert!(!out.contains("bad"), "got: {out}");
        assert!(out.contains("ok"), "got: {out}");
    }

    #[test]
    fn trailing_comment_on_define_excluded_from_body() {
        let out = pp("`define TMAX 326.85 // celsius limit\nt = `TMAX + 1;\n");
        assert!(out.contains("t = 326.85 + 1;"), "got: {out}");
    }

    #[test]
    fn define_undef_ordering_is_honored() {
        let src = "`define X 1\na = `X;\n`undef X\n`define X 2\nb = `X;\n";
        let out = pp(src);
        assert!(out.contains("a = 1;"), "got: {out}");
        assert!(out.contains("b = 2;"), "got: {out}");
    }

    #[test]
    fn use_before_redefinition_keeps_old_value() {
        let src = "`define V 10\nfirst = `V;\n`define V 20\nsecond = `V;\n";
        let out = pp(src);
        assert!(out.contains("first = 10;"), "got: {out}");
        assert!(out.contains("second = 20;"), "got: {out}");
    }

    #[test]
    fn macro_continuation_survives_both_comment_forms() {
        let source = r#"`define SUM(a,b) a + // line \
    b + /* wrapped \
    comment \
    ends */ 3
`ifdef MISSING
`define UNUSED // continued \
`define WRONG 1
`endif
`ifdef WRONG
bad
`endif
result = `SUM(5,7);
"#;
        for input in [source.to_owned(), source.replace('\n', "\r\n")] {
            let output = pp(&input);
            assert_eq!(output.lines().count(), input.lines().count());
            assert_eq!(
                output.split_whitespace().collect::<String>(),
                "result=5+7+3;"
            );
        }
    }

    #[test]
    fn include_operands_expand_before_resolution_in_a_sealed_bundle() {
        let bundle = crate::VirtualSourceBundle::from_sources(
            "root.va",
            [
                (
                    "root.va",
                    r#"`define NAME "a.vh"
`define FILE(dir,name) `"dir/name`"
`include `NAME
`include `FILE(sub,b.vh)
"#,
                ),
                ("a.vh", "a=1;"),
                ("sub/b.vh", "b=2;"),
            ],
        )
        .unwrap();
        let provider = crate::virtual_source::VirtualBundleProvider::new(
            &bundle,
            crate::VirtualCompileLimits::default(),
        );
        let mut preprocessor = Preprocessor::new();
        let output = preprocessor
            .preprocess_provider_root_mapped(&provider, Path::new("root.va"))
            .unwrap();
        assert_eq!(
            output.source.split_whitespace().collect::<String>(),
            "a=1;b=2;"
        );
        let includes = preprocessor.take_include_graph();
        assert_eq!(includes.len(), 2);
        assert_eq!(includes[0].requested_path, "a.vh");
        assert_eq!(includes[1].requested_path, "sub/b.vh");
    }

    #[test]
    fn multiline_define_continuation() {
        let src = "`define BIG(a) ((a) + \\\n  1.0)\nr = `BIG(z);\n";
        let out = pp(src);
        let normalized: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(normalized.contains("r = ((z) + 1.0);"), "got: {out}");
    }

    #[test]
    fn multiline_invocation_pulls_lines() {
        let src = "`define ADD(a,b) ((a)+(b))\ns = `ADD(x,\n        y);\n";
        let out = pp(src);
        assert!(out.contains("s = ((x)+(y));"), "got: {out}");
    }

    #[test]
    fn ifdef_else_endif() {
        let src = "`define FEATURE\n`ifdef FEATURE\nyes\n`else\nno\n`endif\n";
        let out = pp(src);
        assert!(out.contains("yes"));
        assert!(!out.contains("no"));

        let src2 = "`ifdef MISSING\nyes\n`else\nno\n`endif\n";
        let out2 = pp(src2);
        assert!(!out2.contains("yes"));
        assert!(out2.contains("no"));
    }

    #[test]
    fn nested_ifdef_in_skipped_region() {
        let src = "`ifdef OUTER\n`ifdef INNER\na\n`endif\nb\n`endif\nc\n";
        let out = pp(src);
        assert!(!out.contains('a'));
        assert!(!out.contains('b'));
        assert!(out.contains('c'));
    }

    #[test]
    fn elsif_chain() {
        let src = "`define B\n`ifdef A\n1\n`elsif B\n2\n`else\n3\n`endif\n";
        let out = pp(src);
        assert!(out.contains('2'), "got: {out}");
        assert!(!out.contains('1'));
        assert!(!out.contains('3'));
    }

    #[test]
    fn mutually_recursive_macros_error() {
        let src = "`define A `B\n`define B `A\nx = `A;\n";
        let error = Preprocessor::new().preprocess_source(src).unwrap_err();
        assert!(
            error
                .message
                .starts_with("recursive macro `A (`A -> `B -> `A)"),
            "{error}"
        );
    }

    #[test]
    fn self_replacement_is_recursion_even_if_the_line_is_unchanged() {
        let error = Preprocessor::new()
            .preprocess_source("`define F(x) `F(x)\n`F(b)\n")
            .unwrap_err();
        assert_eq!(error.line, 2);
        assert!(error.message.starts_with("recursive macro `F (`F -> `F)"));
    }

    #[test]
    fn multiplying_recursion_stops_before_exhausting_the_byte_budget() {
        let mut pp = Preprocessor::new();
        pp.preprocess_source("`define A `B `B\n`define B `A\n")
            .unwrap();
        let error = pp.expand_macros_at("`A", 3, 64).unwrap_err();
        assert!(
            error
                .message
                .starts_with("recursive macro `A (`A -> `B -> `A)")
        );
    }

    #[test]
    fn discarded_recursive_arguments_do_not_abort_unrelated_expansion() {
        let out = pp("`define IGNORE(x) 1\n\
            `define LOOP `LOOP\n\
            `define SAFE `IGNORE(`SAFE)\n\
            `define A `B\n`define B `C + `C + `C + `C\n`define C 2\n\
            `IGNORE(`LOOP) `SAFE `A\n");
        assert_eq!(out.trim(), "1 1 2 + 2 + 2 + 2");
    }

    /// Deep nesting that terminates is not recursion: 300 nested `F(...)
    /// used to fail as "Macro expansion did not terminate (recursive
    /// `define?)". Nesting past the bound says it is a bound.
    #[test]
    fn deep_macro_nesting_expands_and_its_bound_is_not_called_recursion() {
        let nested = |depth: usize| {
            format!(
                "`define F(a) (a)\ny = {}x{};\n",
                "`F(".repeat(depth),
                ")".repeat(depth)
            )
        };
        let out = pp(&nested(300));
        assert!(out.contains(&format!("y = {}x{};", "(".repeat(300), ")".repeat(300))));
        let error = Preprocessor::new()
            .preprocess_source(&nested(1100))
            .unwrap_err();
        assert!(
            error
                .message
                .starts_with("macro invocations nest more than 1024 levels deep"),
            "{error}"
        );
    }

    /// IEEE 1800-2017 section 22.13: `__FILE__ and `__LINE__, including from
    /// a macro body (the line of the use) and inside an included file. They
    /// used to fail as undefined macros.
    #[test]
    fn file_and_line_macros_name_the_use_site() {
        let out = pp("`define WHERE `__LINE__\n\ny = `__LINE__ + `WHERE;\n");
        assert!(out.contains("y = 3 + 3;"), "got: {out}");

        let bundle = crate::VirtualSourceBundle::from_sources(
            "root.va",
            [
                ("root.va", "a = `__LINE__;\n`include \"dir/child.vams\"\n"),
                ("dir/child.vams", "\nb = `__FILE__; c = `__LINE__;\n"),
            ],
        )
        .unwrap();
        let provider = crate::virtual_source::VirtualBundleProvider::new(
            &bundle,
            crate::VirtualCompileLimits::default(),
        );
        let mut preprocessor = Preprocessor::new();
        let out = preprocessor
            .preprocess_provider_root_mapped(&provider, Path::new("root.va"))
            .unwrap()
            .source;
        assert!(preprocessor.expanded_file_name());
        assert!(out.contains("a = 1;"), "got: {out}");
        assert!(out.contains("b = \"dir/child.vams\"; c = 2;"), "got: {out}");
    }

    #[test]
    fn keyword_markers_are_relocatable_but_keep_distinct_source_origins() {
        let bundle = crate::VirtualSourceBundle::from_sources(
            "unit.v",
            [
                (
                    "unit.v",
                    "`include \"a/defs.svh\"\n`include \"b/defs.svh\"\n",
                ),
                ("a/defs.svh", "module first; endmodule\n"),
                ("b/defs.svh", "module second; endmodule\n"),
            ],
        )
        .unwrap();
        let provider = crate::virtual_source::VirtualBundleProvider::new(
            &bundle,
            crate::VirtualCompileLimits::default(),
        );
        let mut pp = Preprocessor::new();
        let expanded = pp
            .preprocess_provider_root_mapped(&provider, Path::new("unit.v"))
            .unwrap();
        assert!(!pp.expanded_file_name());
        assert!(!expanded.source.contains("/defs.svh"));
        let origins: Vec<_> = expanded
            .segments
            .iter()
            .filter_map(|segment| {
                expanded.source[segment.expanded_start..segment.expanded_end]
                    .contains("the SystemVerilog file `defs.svh`")
                    .then_some(segment.logical_path.as_path())
            })
            .collect();
        assert_eq!(origins, [Path::new("a/defs.svh"), Path::new("b/defs.svh")]);
    }

    #[test]
    fn macro_not_expanded_inside_string() {
        let out = pp("`define NAME bob\ns = \"`NAME\";\n");
        assert!(out.contains("\"`NAME\""), "got: {out}");
    }

    #[test]
    fn macro_text_operators_quote_escape_and_join() {
        // Icarus 13 (`-g2005`) prints `FAILED. x: expected 0111` for the
        // first use; the others follow IEEE 1800-2017 section 22.5.1.
        let out = pp(concat!(
            "`define check(val, exp) $display(\"%s: %b\", `\"val`\", exp);\n",
            "`check(x, 4'b0111)\n",
            "`define Q(a) `\"a says `\\`\"hi`\\`\"`\"\n",
            "s = `Q(bob);\n",
            "`define J(p, q) p``_``q\n",
            "y = `J(left, right);\n",
            "`define PLAIN `\"text`\"\n",
            "t = `PLAIN;\n",
        ));
        assert!(
            out.contains("$display(\"%s: %b\", \"x\", 4'b0111);"),
            "got: {out}"
        );
        assert!(out.contains("s = \"bob says \\\"hi\\\"\";"), "got: {out}");
        assert!(out.contains("y = left_right;"), "got: {out}");
        assert!(out.contains("t = \"text\";"), "got: {out}");
    }

    #[test]
    fn line_count_preserved() {
        let src = "`define X 1\n/* multi\nline\ncomment */\nx = `X;\n";
        let out = pp(src);
        assert_eq!(out.matches('\n').count(), 5, "got: {out:?}");
        // "x = 1;" must sit on the 5th line for span fidelity.
        assert_eq!(out.lines().nth(4), Some("x = 1;"), "got: {out:?}");
    }

    #[test]
    fn unterminated_block_comment_errors() {
        assert!(
            Preprocessor::new()
                .preprocess_source("/* never closed\nmodule x;\n")
                .is_err()
        );
    }

    #[test]
    fn word_boundary_in_macro_body_substitution() {
        // Parameter "a" must not be replaced inside the identifier "axis".
        let out = pp("`define F(a) (axis + a)\ny = `F(3);\n");
        assert!(out.contains("y = (axis + 3);"), "got: {out}");
    }

    #[test]
    fn predefined_vams_macros() {
        for name in VAMS_MACROS {
            let source = format!("`undef {name}\n`ifdef {name}\nvams\n`else\noff\n`endif\n");
            assert_eq!(pp(&source).trim(), "vams");
            let mut configured = Preprocessor::new();
            configured.undefine(name);
            assert_eq!(configured.preprocess_source(&source).unwrap().trim(), "off");
        }
        for name in [
            "__VAMS_ENABLE__",
            "__VAMS_COMPACT_MODELING__",
            "__VAMS_OTHER",
        ] {
            let source = format!("`define {name} 0\n");
            let error = Preprocessor::new().preprocess_source(&source).unwrap_err();
            assert_eq!(error.line, 1);
            assert!(error.message.contains("reserved"));
            pp(&format!("`ifdef ABSENT\n{source}`endif\n"));
        }
    }
}
