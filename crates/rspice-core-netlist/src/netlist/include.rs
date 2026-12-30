//! .INCLUDE and .LIB directive processing
//!
//! Handles file inclusion for SPICE netlists, supporting:
//! - `.INCLUDE "filename"` - Include entire file contents
//! - `.INC "filename"` / `.INCL "filename"` - HSPICE/Xyce include aliases
//! - `.LIB "filename" [section]` - Include library section
//!
//! Features:
//! - Relative path resolution from parent file
//! - Circular inclusion detection
//! - Library section extraction
//! - Case-insensitive matching for Windows compatibility

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::{
    NetlistSourceLocation, ParseError, ParseWithAbortError, UnreadSourceReason, UnreadSourceRegion,
    display_source_path, ensure_parse_not_aborted, finish_non_aborting_parse,
    map_abort_parse_error, poll_parse_abort, poll_parse_text,
    read_file_with_encoding_limited_with_abort,
};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::config::ExpressionDialect;
/// Every path a deck writes, not only an include's, resolves by this rule.
pub use crate::naming::source_path_literal_to_host_path;
use crate::naming::spice_relative_path;
use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};

mod expanded_lines;
pub use expanded_lines::ExpandedLineMap;

/// One source-aware item in an include-expanded netlist.
///
/// Source boundaries are out-of-band so they cannot collide with authored
/// SPICE directives or perturb expanded-text line numbering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExpandedSourceItem {
    EnterSource {
        path: PathBuf,
        declaration: Option<super::parser::dialect::Declaration>,
    },
    Line {
        text: String,
        origin: NetlistSourceLocation,
    },
    EndCard {
        origin: NetlistSourceLocation,
    },
    ExitSource {
        path: PathBuf,
        eof_line: usize,
    },
}

/// Include-expanded source retaining exact ownership of every physical line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ExpandedSource {
    pub(crate) items: Vec<ExpandedSourceItem>,
    /// Lines of the expanded sources left out because they sit in an inline
    /// `.lib` section nothing selected.
    pub(crate) unread: Vec<UnreadSourceRegion>,
    rendered_bytes: usize,
    implicit_title: Option<String>,
}

/// Peak source sizes charged by one include expansion, before control
/// extraction. Repeated includes expand each time but share a file read.
#[derive(Debug)]
pub(super) struct ExpansionBytes {
    expanded: usize,
    dependencies: usize,
}

impl ExpansionBytes {
    pub(super) fn ensure(&self, limits: ResourceLimits) -> Result<(), ParseError> {
        ResourceLimitError::ensure(
            ResourceKind::DependencySourceBytes,
            self.dependencies,
            limits.max_dependency_source_bytes,
        )?;
        ResourceLimitError::ensure(
            ResourceKind::ExpandedSourceBytes,
            self.expanded,
            limits.max_expanded_source_bytes,
        )?;
        Ok(())
    }
}

impl ExpandedSource {
    pub(crate) fn implicit_title(&self) -> Option<&str> {
        self.implicit_title.as_deref()
    }

    pub(crate) fn set_implicit_title(&mut self, title: String) {
        self.implicit_title = Some(title);
    }

    pub(crate) fn render(&self) -> String {
        let mut output = String::with_capacity(self.rendered_bytes);
        for item in &self.items {
            if let ExpandedSourceItem::Line { text, .. } = item {
                output.push_str(text);
                output.push('\n');
            }
        }
        output
    }

    fn append_limited(&mut self, other: Self, limit: usize) -> Result<(), ParseError> {
        let requested = self.rendered_bytes.saturating_add(other.rendered_bytes);
        ResourceLimitError::ensure(ResourceKind::ExpandedSourceBytes, requested, limit)?;
        self.rendered_bytes = requested;
        self.items.extend(other.items);
        self.unread.extend(other.unread);
        Ok(())
    }

    fn push_limited(&mut self, item: ExpandedSourceItem, limit: usize) -> Result<(), ParseError> {
        let additional = match &item {
            ExpandedSourceItem::Line { text, .. } => text.len().saturating_add(1),
            _ => 0,
        };
        let requested = self.rendered_bytes.saturating_add(additional);
        ResourceLimitError::ensure(ResourceKind::ExpandedSourceBytes, requested, limit)?;
        self.rendered_bytes = requested;
        self.items.push(item);
        Ok(())
    }
}

/// What [`IncludeProcessor::read_library_with_abort`] read: each selection of
/// the library root, `None` first and then each section the root defines in
/// the order it defines them, with the lines it read or why it could not.
#[derive(Debug)]
pub(crate) struct LibraryReading {
    pub(crate) selections: Vec<(Option<String>, Result<ExpandedSource, ParseError>)>,
}

/// An immutable, in-memory set of canonical source files.
///
/// A sealed bundle is deliberately content-only: resolving an include checks
/// this map and never consults the filesystem. Callers are responsible for
/// reading and authenticating every source before constructing the bundle.
#[derive(Clone, Default)]
pub struct SealedSourceBundle {
    sources: BTreeMap<PathBuf, Arc<str>>,
    edges: BTreeMap<(PathBuf, String), PathBuf>,
    /// Portable source identity used to recognize Windows paths after a
    /// project is restored in a browser or on another desktop platform.
    /// Native Unix paths remain case-sensitive; Windows drive/UNC identities
    /// are separator-normalized and case-folded.
    portable_identities: BTreeMap<String, PathBuf>,
    /// Whether a request no edge names is looked for among the members from
    /// its owner's folder: a deck kept as text, whose files carry no edges.
    relative: bool,
}

impl std::fmt::Debug for SealedSourceBundle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sources = self
            .sources
            .iter()
            .map(|(path, content)| (path, content.len()))
            .collect::<Vec<_>>();
        formatter
            .debug_struct("SealedSourceBundle")
            .field("sources", &sources)
            .field("edges", &self.edges)
            .finish()
    }
}

/// One authenticated include-resolution decision captured while the source
/// closure was imported. Runtime sealed resolution follows these edges instead
/// of reconstructing host filesystem semantics.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SealedSourceEdge {
    pub owner: PathBuf,
    pub requested_path: String,
    pub target: PathBuf,
}

impl SealedSourceBundle {
    /// Construct a bundle from canonical absolute paths and their exact UTF-8
    /// contents. Duplicate canonical identities are rejected instead of being
    /// silently replaced.
    pub fn try_new(
        sources: impl IntoIterator<Item = (PathBuf, String)>,
    ) -> Result<Self, ParseError> {
        Self::try_new_with_edges(sources, std::iter::empty())
    }

    /// Construct a bundle with authenticated include-resolution edges.
    pub fn try_new_with_edges(
        sources: impl IntoIterator<Item = (PathBuf, String)>,
        edges: impl IntoIterator<Item = SealedSourceEdge>,
    ) -> Result<Self, ParseError> {
        let mut bundle = Self::default();
        for (path, content) in sources {
            if !is_portable_absolute_source_path(&path) {
                return Err(ParseError::Syntax {
                    line: 0,
                    message: format!(
                        "Sealed source path must be an absolute canonical path: {}",
                        path.display()
                    ),
                });
            }
            let path = lexically_normalize_path(&path);
            if bundle.sources.contains_key(&path) {
                return Err(ParseError::Syntax {
                    line: 0,
                    message: format!("Duplicate sealed source path: {}", path.display()),
                });
            }

            let identity = portable_source_path_identity(&path);
            if let Some(existing) = bundle.portable_identities.get(&identity) {
                return Err(ParseError::Syntax {
                    line: 0,
                    message: format!(
                        "Duplicate sealed source identity: {} and {}",
                        existing.display(),
                        path.display()
                    ),
                });
            }
            bundle.portable_identities.insert(identity, path.clone());

            bundle.sources.insert(path, Arc::from(content));
        }

        for edge in edges {
            let owner = bundle
                .canonical_member(&edge.owner)
                .ok_or_else(|| ParseError::Syntax {
                    line: 0,
                    message: format!(
                        "Sealed dependency edge owner is not a bundle member: {}",
                        edge.owner.display()
                    ),
                })?;
            let target =
                bundle
                    .canonical_member(&edge.target)
                    .ok_or_else(|| ParseError::Syntax {
                        line: 0,
                        message: format!(
                            "Sealed dependency edge target is not a bundle member: {}",
                            edge.target.display()
                        ),
                    })?;
            let requested_path = normalize_source_path_literal(&edge.requested_path)?;
            let key = (owner.clone(), requested_path.clone());
            if let Some(existing) = bundle.edges.get(&key) {
                if existing != &target {
                    return Err(ParseError::Syntax {
                        line: 0,
                        message: format!(
                            "Conflicting sealed dependency edges for '{}' in '{}': '{}' and '{}'",
                            requested_path,
                            owner.display(),
                            existing.display(),
                            target.display()
                        ),
                    });
                }
                continue;
            }
            bundle.edges.insert(key, target);
        }
        Ok(bundle)
    }

    /// Construct a bundle that also resolves a request no edge names, from
    /// its owner's folder among the members: a deck the project keeps as
    /// text and the files kept beside it, by their paths from the deck,
    /// which carry no edges. A request for a file that is not a member, an
    /// absolute path among them, is not found.
    pub fn try_new_relative(
        sources: impl IntoIterator<Item = (PathBuf, String)>,
    ) -> Result<Self, ParseError> {
        Self::try_new_relative_with_edges(sources, std::iter::empty())
    }

    /// [`Self::try_new_relative`], with authenticated edges that resolve
    /// first: the model sources a deck kept as text reads beside its own.
    pub fn try_new_relative_with_edges(
        sources: impl IntoIterator<Item = (PathBuf, String)>,
        edges: impl IntoIterator<Item = SealedSourceEdge>,
    ) -> Result<Self, ParseError> {
        let mut bundle = Self::try_new_with_edges(sources, edges)?;
        bundle.relative = true;
        Ok(bundle)
    }

    /// Number of authenticated source members in this bundle.
    pub fn len(&self) -> usize {
        self.sources.len()
    }

    /// Whether the bundle contains no source members.
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    fn canonical_member(&self, candidate: &Path) -> Option<PathBuf> {
        let candidate = lexically_normalize_path(candidate);
        if let Some((path, _)) = self.sources.get_key_value(&candidate) {
            return Some(path.clone());
        }

        self.portable_identities
            .get(&portable_source_path_identity(&candidate))
            .cloned()
    }

    fn content(&self, path: &Path) -> Option<Arc<str>> {
        let canonical = self.canonical_member(path)?;
        self.sources.get(&canonical).cloned()
    }

    fn resolve_edge(&self, owner: &Path, requested_path: &str) -> Result<PathBuf, ParseError> {
        let owner = self
            .canonical_member(owner)
            .ok_or_else(|| ParseError::Syntax {
                line: 0,
                message: format!(
                    "Include owner is not present in the verified sealed source bundle: {}",
                    owner.display()
                ),
            })?;
        let requested_path = normalize_source_path_literal(requested_path)?;
        if let Some(target) = self.edges.get(&(owner.clone(), requested_path.clone())) {
            return Ok(target.clone());
        }
        if self.relative {
            return self.resolve_relative(&owner, &requested_path);
        }
        Err(ParseError::Syntax {
            line: 0,
            message: format!(
                "{} reads '{}', which is not among the files read with it; add it again together with every file it reads",
                display_source_path(&owner),
                requested_path
            ),
        })
    }

    /// The member `requested` names from the folder of `owner`, on every
    /// host alike: a `..` above the top folder stays at the top, as it does
    /// on a disk. An absolute path names a file outside the members, which
    /// only a file on disk could be.
    fn resolve_relative(&self, owner: &Path, requested: &str) -> Result<PathBuf, ParseError> {
        if is_portable_absolute_source_path(Path::new(requested))
            || windows_drive_relative_suffix(requested).is_some()
        {
            return Err(ParseError::SourceNotInDeck {
                origin: None,
                requested: requested.to_owned(),
                outside: true,
            });
        }
        let folder = portable_source_path_identity(owner.parent().unwrap_or(Path::new("/")));
        // A drive keeps its letter; any other identity is under `/`.
        let anchored = usize::from(is_windows_source_path_literal(&folder));
        let mut parts = folder
            .split('/')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        for part in requested.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if parts.len() > anchored {
                        parts.pop();
                    }
                }
                part => parts.push(part),
            }
        }
        let candidate = if anchored == 1 {
            parts.join("/")
        } else {
            format!("/{}", parts.join("/"))
        };
        self.canonical_member(Path::new(&candidate))
            .ok_or_else(|| ParseError::SourceNotInDeck {
                origin: None,
                requested: requested.to_owned(),
                outside: false,
            })
    }
}

//=============================================================================
// Include Processor
//=============================================================================

/// Processes .INCLUDE and .LIB directives
///
/// Maintains state to prevent infinite recursion from circular includes
/// and resolves relative paths based on the including file's location.
#[derive(Debug)]
pub struct IncludeProcessor {
    /// Base directory for resolving relative paths
    base_dir: PathBuf,
    /// Execution directory used as Xyce's final relative include fallback
    execution_dir: PathBuf,
    /// Currently active include/lib stack entries used for recursion detection
    active_includes: HashSet<IncludeKey>,
    /// Additional library search paths
    lib_paths: Vec<PathBuf>,
    explicit_search_paths_only: bool,
    /// Optional authenticated in-memory resolver. When present, every source
    /// lookup is confined to this bundle and filesystem fallback is forbidden.
    sealed_sources: Option<SealedSourceBundle>,
    /// Host-backed editor snapshots. Sealed processors never consult these.
    editor_sources: HashMap<PathBuf, Arc<str>>,
    /// Shared parsing and expansion resource policy.
    resource_limits: ResourceLimits,
    /// Canonical dependency sources retained once per expansion. Reusing an
    /// Arc both makes parsing deterministic if a file changes mid-run and
    /// avoids repeated I/O for libraries selected through multiple sections.
    source_cache: Mutex<DependencySourceCache>,
    /// Largest prepared file charged before selecting any library sections.
    largest_source_bytes: usize,
    /// Current include depth
    current_depth: usize,
    /// Exact successful filesystem/sealed-bundle reads performed while
    /// expanding the current source. This is an execution-derived audit trail,
    /// not a second dependency resolver.
    resolved_dependencies: Vec<ResolvedIncludeDependency>,
    /// Dialect whose rule decides what a `.END` card in an included source
    /// does: Xyce stops reading that source there, ngspice comments the card
    /// out and reads on.
    expression_dialect: ExpressionDialect,
    caller_dialect: Option<crate::config::SpiceDialect>,
    read_as_include: bool,
    /// Top-level Spectre names read so far in this expansion. An included
    /// Spectre source shares the deck's top level, so two of its files that
    /// spell one name in two cases are refused as one file would be.
    spectre_names: super::spectre_adapter::SpectreDeckNames,
    /// How each source's text is read before it is expanded; `None` reads it
    /// as written.
    source_text_filter: Option<SourceTextFilter>,
    /// Each dependency source as this expansion reads it, prepared on its
    /// first read. A model library selected through many sections is
    /// filtered, adapted and indexed once.
    prepared_sources: HashMap<PathBuf, Arc<PreparedSource>>,
}

/// A source's text as an expansion reads it (after the reading filter and
/// Spectre adaptation), with where its lines and section cards are.
#[derive(Debug)]
struct PreparedSource {
    text: Arc<str>,
    /// Filter once for all repeated includes and library selections.
    may_declare: bool,
    spectre_names: Option<super::spectre_adapter::SpectreSourceNames>,
    /// Byte range of each line, split as [`str::lines`] splits the text.
    lines: Vec<std::ops::Range<usize>>,
    /// The lines holding a `.lib` or `.ENDL` card, ascending. Inside a
    /// section left out no other line is read, so expansion skips to these.
    section_cards: Vec<usize>,
}

impl PreparedSource {
    fn new(
        path: &Path,
        content: Arc<str>,
        abort: &dyn AbortSignal,
    ) -> Result<Self, ParseWithAbortError> {
        let (adapted, spectre_names) = super::spectre_adapter::adapt_spectre_source(path, &content)
            .map_err(|error| spectre_adaptation_error(path, error))?;
        let text = match adapted {
            std::borrow::Cow::Borrowed(_) => Arc::clone(&content),
            std::borrow::Cow::Owned(text) => Arc::from(text),
        };
        let mut lines = Vec::new();
        let mut section_cards = Vec::new();
        let mut start = 0;
        for (line_index, piece) in text.split_inclusive('\n').enumerate() {
            poll_parse_abort(abort, line_index)?;
            let line = piece
                .strip_suffix('\n')
                .map_or(piece, |line| line.strip_suffix('\r').unwrap_or(line));
            let trimmed = line.trim();
            if trimmed.starts_with('.')
                && split_directive(trimmed).is_some_and(|(directive, _)| {
                    matches_ignore_ascii_case(directive, &[".lib", ".endl"])
                })
            {
                section_cards.push(line_index);
            }
            lines.push(start..start + line.len());
            start += piece.len();
        }
        Ok(Self {
            may_declare: super::parser::dialect::may_declare(&text),
            text,
            spectre_names,
            lines,
            section_cards,
        })
    }

    /// The first line at or after `line_index` that a section left out reads.
    fn next_section_card(&self, line_index: usize) -> Option<usize> {
        let position = self
            .section_cards
            .partition_point(|&card| card < line_index);
        self.section_cards.get(position).copied()
    }
}

fn spectre_adaptation_error(
    path: &Path,
    error: super::spectre_adapter::SpectreModelAdapterError,
) -> ParseWithAbortError {
    ParseError::Syntax {
        line: error.line,
        message: format!(
            "{}:{}: Spectre model-library adaptation failed: {}",
            display_source_path(path),
            error.line,
            error.message
        ),
    }
    .into()
}

/// A reading of one source's text, given its path.
type SourceTextFilter = for<'a> fn(&Path, &'a str) -> std::borrow::Cow<'a, str>;

#[derive(Debug, Default)]
struct DependencySourceCache {
    retained_bytes: usize,
    sources: HashMap<PathBuf, Arc<str>>,
}

/// One stage of the ordered chain [`IncludeProcessor`] walks when it resolves
/// a source directive. The variants are exactly the resolver's steps, in the
/// order it tries them; there is no stage the resolver does not implement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IncludeSearchStage {
    /// A Windows drive-relative literal (`C:models\x.lib`), rebased on the
    /// top-level netlist directory. This stage stands alone: a drive-relative
    /// literal never falls through to the relative chain.
    DriveRelative,
    /// The written literal is already an absolute host path.
    Absolute,
    /// The directory of the file that wrote the directive.
    IncludingFile,
    /// The directory of the top-level netlist.
    TopLevel,
    /// The execution directory of the run.
    Execution,
    /// A configured library search path, in the order it was added.
    LibraryPath(usize),
    /// A conventional library directory beside the including file.
    Conventional(&'static str),
    /// An authenticated in-memory edge. No host path was examined.
    SealedEdge,
}

impl std::fmt::Display for IncludeSearchStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DriveRelative => formatter.write_str("drive-relative"),
            Self::Absolute => formatter.write_str("absolute"),
            Self::IncludingFile => formatter.write_str("including-file directory"),
            Self::TopLevel => formatter.write_str("top-level directory"),
            Self::Execution => formatter.write_str("execution directory"),
            Self::LibraryPath(index) => write!(formatter, "search path {}", index + 1),
            Self::Conventional(name) => write!(formatter, "{name}/"),
            Self::SealedEdge => formatter.write_str("authenticated source bundle"),
        }
    }
}

/// One candidate the resolver examined while walking the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeSearchCandidate {
    stage: IncludeSearchStage,
    path: PathBuf,
    exists: bool,
}

impl IncludeSearchCandidate {
    /// Which step of the chain produced this candidate.
    pub const fn stage(&self) -> IncludeSearchStage {
        self.stage
    }

    /// The exact host path the resolver tested.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether a file was present at this candidate when the chain was walked.
    pub const fn exists(&self) -> bool {
        self.exists
    }
}

/// The ordered chain walked for one source directive, and the candidate that
/// won it.
///
/// The chain is recorded in full, including candidates behind the winner, so a
/// caller can state where a dependency came from and detect a second file of
/// the same relative name later in the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeResolution {
    resolved: PathBuf,
    stage: IncludeSearchStage,
    tried: Vec<IncludeSearchCandidate>,
}

impl IncludeResolution {
    /// The path the directive resolved to.
    pub fn resolved(&self) -> &Path {
        &self.resolved
    }

    /// The chain step that produced [`Self::resolved`].
    pub const fn stage(&self) -> IncludeSearchStage {
        self.stage
    }

    /// Every candidate examined, in chain order.
    pub fn tried(&self) -> &[IncludeSearchCandidate] {
        &self.tried
    }

    /// Candidates behind the winner that also exist.
    ///
    /// A non-empty result means the same relative name names more than one
    /// file on the chain and an earlier stage decided which one the deck gets.
    pub fn shadowed(&self) -> impl Iterator<Item = &IncludeSearchCandidate> {
        self.tried
            .iter()
            .skip_while(|candidate| !candidate.exists)
            .skip(1)
            .filter(|candidate| candidate.exists)
    }

    fn won(stage: IncludeSearchStage, resolved: PathBuf) -> Self {
        Self {
            tried: vec![IncludeSearchCandidate {
                stage,
                path: resolved.clone(),
                exists: true,
            }],
            stage,
            resolved,
        }
    }
}

/// Conventional library directories tried beside the including file after
/// every configured search path has missed.
const CONVENTIONAL_LIBRARY_DIRECTORIES: [&str; 4] = ["lib", "models", "../lib", "../models"];

/// A folder a search for a missing file looked in, as the reader of the
/// deck in `deck_folder` knows it: the deck's folder, a folder in it or
/// beside it by its path from the deck (`lib/`, `../models/`), or else its
/// full path.
fn describe_folder(folder: &Path, deck_folder: &Path) -> String {
    let folder = lexically_normalize_path(folder);
    let deck_folder = lexically_normalize_path(deck_folder);
    if folder == deck_folder {
        return "the deck's folder".to_owned();
    }
    let from = |base: &Path, up: &str| {
        let rest = folder.strip_prefix(base).ok()?;
        let mut text = up.to_owned();
        for part in rest.components() {
            text.push_str(&part.as_os_str().to_string_lossy());
            text.push('/');
        }
        Some(text)
    };
    let related = folder.is_absolute() == deck_folder.is_absolute();
    related
        .then(|| {
            from(&deck_folder, "")
                .or_else(|| deck_folder.parent().and_then(|parent| from(parent, "../")))
        })
        .flatten()
        .unwrap_or_else(|| display_source_path(&folder))
}

/// One exact external source edge resolved by [`IncludeProcessor`]. The source
/// bytes are the complete referenced file (including unselected `.lib`
/// sections), so callers can retain a truthful, reconstructable source bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIncludeDependency {
    owner_path: PathBuf,
    directive_line: usize,
    requested_path: String,
    resolved_path: PathBuf,
    selected_section: Option<String>,
    source: Arc<str>,
    resolution: IncludeResolution,
}

impl ResolvedIncludeDependency {
    pub fn owner_path(&self) -> &Path {
        &self.owner_path
    }

    pub const fn directive_line(&self) -> usize {
        self.directive_line
    }

    pub fn requested_path(&self) -> &str {
        &self.requested_path
    }

    pub fn resolved_path(&self) -> &Path {
        &self.resolved_path
    }

    pub fn selected_section(&self) -> Option<&str> {
        self.selected_section.as_deref()
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// The text of [`Self::source`], shared with this record.
    pub fn shared_source(&self) -> Arc<str> {
        Arc::clone(&self.source)
    }

    /// The ordered chain this edge was resolved through.
    pub const fn resolution(&self) -> &IncludeResolution {
        &self.resolution
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct IncludeKey {
    path: PathBuf,
    section: Option<String>,
}

#[derive(Debug)]
struct InlineLibFrame {
    name: String,
    opened_at_line: usize,
    selected: bool,
}

/// The inline `.lib name` ... `.endl` sections open at one point of a source.
///
/// A source reads a section only when the `.lib` card that brought the source
/// in selects it by name and every section around it is read as well; a root
/// selects none. Each outermost section left out is recorded as unread. The
/// include processor and the in-memory parse both decide sections here.
#[derive(Debug, Default)]
struct InlineLibrarySections {
    frames: Vec<InlineLibFrame>,
}

impl InlineLibrarySections {
    /// Whether a line at this point is read: no section is open, or the
    /// innermost open one is selected.
    fn reading(&self) -> bool {
        self.frames.last().is_none_or(|frame| frame.selected)
    }

    /// Open the section `name` on `line`, answering whether it is one of
    /// the `selected` sections, ignoring case.
    fn open(&mut self, name: String, line: usize, selected: &[&str]) -> bool {
        let selected = self.reading()
            && selected
                .iter()
                .any(|wanted| name.eq_ignore_ascii_case(wanted));
        self.frames.push(InlineLibFrame {
            name,
            opened_at_line: line,
            selected,
        });
        selected
    }

    /// Close the innermost section at the `.endl` on `line`, recording the
    /// lines between the two cards when it is the outermost section left out.
    fn close(
        &mut self,
        end_name: Option<&str>,
        line: usize,
        source: Option<&Path>,
        unread: &mut Vec<UnreadSourceRegion>,
    ) -> Result<(), ParseError> {
        let Some(frame) = self.frames.pop() else {
            return Err(ParseError::Syntax {
                line,
                message: ".ENDL encountered without an open .LIB section".to_string(),
            });
        };
        // The label on `.ENDL` is documentation, not structure: every
        // reference simulator closes the innermost open section and ignores
        // the name. Enforcing a match here reads as stricter and safer, but it
        // rejects real foundry PDKs over typos that change no semantics —
        // GlobalFoundries' GF180MCU `sm141064.ngspice` closes its `.LIB dio`
        // section with `.endl diode`, and no other simulator notices. Warn so
        // the typo is still visible, then close the frame the way the deck's
        // author observed it behaving.
        if let Some(end_name) = end_name
            && !end_name.eq_ignore_ascii_case(&frame.name)
        {
            log::warn!(
                "line {line}: .ENDL section '{end_name}' does not match open .LIB section '{}'; closing '{}'",
                frame.name,
                frame.name
            );
        }
        let first = frame.opened_at_line + 1;
        if !frame.selected && self.reading() && first < line {
            unread.push(UnreadSourceRegion {
                source: source.map(Path::to_path_buf),
                lines: first..=line - 1,
                reason: UnreadSourceReason::LibrarySection { name: frame.name },
            });
        }
        Ok(())
    }

    /// Fail on the innermost section the source opened and never closed.
    fn finish(&self) -> Result<(), ParseError> {
        match self.frames.last() {
            Some(frame) => Err(ParseError::Syntax {
                line: frame.opened_at_line,
                message: format!("Library section '{}' missing .ENDL", frame.name),
            }),
            None => Ok(()),
        }
    }
}

/// The text of a source as the lines that bring it in read it, and the lines
/// it leaves out: the inline `.lib name` ... `.endl` sections those lines
/// select by name, `selected`, ignoring case, and the lines outside every
/// section.
///
/// A root selects no section, so the include processor leaves every one out
/// of a deck parsed from a path. A deck parsed from memory has no processor;
/// this leaves the same sections out of it, decided by the same
/// [`InlineLibrarySections`], and reads a library as the `.lib` lines that
/// select its sections do. Each line left out, the two cards around a
/// section included, becomes an empty line, so every line after it keeps
/// its number. `.include` and external `.lib` cards outside a section are
/// left to the parser, which cannot resolve them from memory.
///
/// # Errors
///
/// A section the source closes without opening, or opens and never closes.
pub fn read_library_sections<'a>(
    content: &'a str,
    selected: &[&str],
) -> Result<(std::borrow::Cow<'a, str>, Vec<UnreadSourceRegion>), ParseError> {
    let defines_sections = content.lines().any(|line| {
        split_directive(line.trim()).is_some_and(|(directive, _)| {
            directive.eq_ignore_ascii_case(".lib") || directive.eq_ignore_ascii_case(".endl")
        })
    });
    if !defines_sections {
        return Ok((std::borrow::Cow::Borrowed(content), Vec::new()));
    }
    let mut sections = InlineLibrarySections::default();
    let mut unread = Vec::new();
    let mut read = String::with_capacity(content.len());
    for (line_index, line) in content.lines().enumerate() {
        let line_number = line_index + 1;
        let trimmed = line.trim();
        let kept = if let Some((name, None)) = split_directive(trimmed)
            .filter(|(directive, _)| directive.eq_ignore_ascii_case(".lib"))
            .and_then(|_| parse_lib_directive(trimmed))
        {
            sections.open(name, line_number, selected);
            false
        } else if let Some(end_name) = parse_endl_directive(trimmed, line_number)? {
            sections.close(end_name.as_deref(), line_number, None, &mut unread)?;
            false
        } else {
            sections.reading()
        };
        if kept {
            read.push_str(line);
        }
        read.push('\n');
    }
    sections.finish()?;
    Ok((std::borrow::Cow::Owned(read), unread))
}

impl IncludeKey {
    fn new(path: PathBuf, section: Option<&str>) -> Self {
        Self {
            path,
            section: section.map(|name| name.to_ascii_uppercase()),
        }
    }

    fn describe(&self) -> String {
        match &self.section {
            Some(section) => format!("{} [{}]", display_source_path(&self.path), section),
            None => display_source_path(&self.path),
        }
    }
}

impl IncludeProcessor {
    /// Create a new include processor
    ///
    /// # Arguments
    /// * `base_path` - Path to the main netlist file (or its directory). A
    ///   path that is no folder on disk is the file's, saved or not yet.
    pub fn new(base_path: &Path) -> Self {
        Self::new_with_execution_dir(base_path, None)
    }

    /// Create a new include processor with an explicit execution directory.
    ///
    /// Xyce resolves nested includes relative to the including file first, then
    /// the top-level netlist directory, then the process execution directory.
    /// Most callers use the top-level directory as the execution directory, but
    /// upstream wrapper tests can intentionally run a deck from another
    /// directory.
    pub fn new_with_execution_dir(base_path: &Path, execution_dir: Option<&Path>) -> Self {
        // A deck read before it is saved names a file that is not on disk
        // yet; its includes still resolve from the folder it names.
        let base_dir = if base_path.is_dir() {
            base_path.to_path_buf()
        } else {
            base_path.parent().unwrap_or(Path::new(".")).to_path_buf()
        };
        Self::with_base_dir(base_dir, execution_dir)
    }

    /// A processor for a root whose directory, `base_dir`, an earlier reading
    /// of it found, so the filesystem is not asked again.
    pub(crate) fn with_base_dir(base_dir: PathBuf, execution_dir: Option<&Path>) -> Self {
        let execution_dir = execution_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| base_dir.clone());

        Self {
            base_dir,
            execution_dir,
            active_includes: HashSet::new(),
            lib_paths: Vec::new(),
            explicit_search_paths_only: false,
            sealed_sources: None,
            editor_sources: HashMap::new(),
            resource_limits: ResourceLimits::default(),
            source_cache: Mutex::new(DependencySourceCache::default()),
            current_depth: 0,
            largest_source_bytes: 0,
            resolved_dependencies: Vec::new(),
            expression_dialect: ExpressionDialect::default(),
            caller_dialect: None,
            read_as_include: false,
            spectre_names: super::spectre_adapter::SpectreDeckNames::default(),
            source_text_filter: None,
            prepared_sources: HashMap::new(),
        }
    }

    /// The directory the root's includes resolve from first.
    pub(crate) fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Restrict relative source lookups to the declaring file's directory
    /// and explicit library paths. Sealed sources always use their own edges.
    #[must_use]
    pub fn with_explicit_search(mut self, explicit_only: bool) -> Self {
        self.explicit_search_paths_only = explicit_only;
        self
    }

    /// Suppress ambient lookups on an existing processor. Adding another
    /// search chain must never reopen an already isolated resolver.
    pub fn restrict_to_explicit_search(&mut self) {
        self.explicit_search_paths_only = true;
    }

    /// Apply an explicit resource policy to subsequent expansion work.
    pub fn with_resource_limits(mut self, resource_limits: ResourceLimits) -> Self {
        self.resource_limits = resource_limits;
        self
    }

    /// Expand every source as `filter` reads it rather than as written. A
    /// model library's materialization reads each source as its import did,
    /// so a run binds exactly the definitions the import listed.
    #[must_use]
    pub fn reading_sources_through(
        mut self,
        filter: for<'a> fn(&Path, &'a str) -> std::borrow::Cow<'a, str>,
    ) -> Self {
        self.source_text_filter = Some(filter);
        self
    }

    /// The text an expansion reads for the source at `path`.
    fn expansion_text(&self, path: &Path, content: Arc<str>) -> Arc<str> {
        let Some(filter) = self.source_text_filter else {
            return content;
        };
        let filtered = match filter(path, &content) {
            std::borrow::Cow::Borrowed(_) => None,
            std::borrow::Cow::Owned(text) => Some(text),
        };
        filtered.map_or(content, Arc::from)
    }

    /// The dependency source at `path`, whose text is `content`, as this
    /// expansion reads it.
    fn prepared_source(
        &mut self,
        path: &Path,
        content: Arc<str>,
        abort: &dyn AbortSignal,
    ) -> Result<Arc<PreparedSource>, ParseWithAbortError> {
        if let Some(source) = self.prepared_sources.get(path) {
            return Ok(Arc::clone(source));
        }
        let text = self.expansion_text(path, content);
        let source = Arc::new(PreparedSource::new(path, text, abort)?);
        self.prepared_sources
            .insert(path.to_path_buf(), Arc::clone(&source));
        Ok(source)
    }

    pub(crate) fn set_root_reading(&mut self, options: &super::NetlistParseOptions) {
        self.caller_dialect = options
            .caller_profile()
            .map(super::SpiceInputProfile::dialect);
        self.read_as_include = options.read_as_include;
    }

    /// Read included sources under `dialect`'s rules.
    pub(crate) fn with_expression_dialect(mut self, dialect: ExpressionDialect) -> Self {
        self.expression_dialect = dialect;
        self
    }

    fn begin_source_operation(&mut self) {
        self.active_includes.clear();
        self.spectre_names.clear();
        self.prepared_sources.clear();
        self.current_depth = 0;
        self.largest_source_bytes = 0;
        self.resolved_dependencies.clear();
        let cache = self
            .source_cache
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.retained_bytes = 0;
        cache.sources.clear();
    }

    pub(super) fn expansion_bytes(&mut self, expanded: &ExpandedSource) -> ExpansionBytes {
        ExpansionBytes {
            expanded: self.largest_source_bytes.max(expanded.rendered_bytes),
            dependencies: self
                .source_cache
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retained_bytes,
        }
    }

    /// Exact dependency edges read by the most recent expansion, in traversal
    /// order. Callers must consume this only after expansion succeeds.
    pub fn resolved_dependencies(&self) -> &[ResolvedIncludeDependency] {
        &self.resolved_dependencies
    }

    /// Take an earlier expansion's dependency edges as this processor's most
    /// recent expansion, for a replay that reuses that expansion's output.
    pub(crate) fn adopt_resolved_dependencies(
        &mut self,
        dependencies: Vec<ResolvedIncludeDependency>,
    ) {
        self.begin_source_operation();
        self.resolved_dependencies = dependencies;
    }

    /// Create a processor that can resolve sources only from an authenticated
    /// in-memory bundle. No path lookup or source read performed by this
    /// processor accesses the filesystem.
    pub fn new_sealed(base_path: &Path, sources: SealedSourceBundle) -> Self {
        let mut processor = Self::new(base_path);
        processor.sealed_sources = Some(sources);
        processor
    }

    /// Add a library search path
    pub fn add_lib_path(&mut self, path: PathBuf) {
        if !self.lib_paths.contains(&path) {
            self.lib_paths.push(path);
        }
    }

    /// Process a .INCLUDE directive
    ///
    /// Reads and returns the entire contents of the specified file.
    ///
    /// # Arguments
    /// * `filename` - Path to include (relative to base_dir or absolute)
    ///
    /// # Returns
    /// The file contents, or an error if the file cannot be read
    pub fn process_include(&mut self, filename: &str) -> Result<String, ParseError> {
        finish_non_aborting_parse(self.process_include_with_abort(filename, &NoAbort))
    }

    /// Process an include directive with cooperative cancellation.
    pub fn process_include_with_abort(
        &mut self,
        filename: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.begin_source_operation();
        let owner = self.base_dir.join("__rspice_include_owner__");
        self.process_include_from_with_abort(&owner, filename, abort)
    }

    /// Process a .LIB directive
    ///
    /// Reads a library file and extracts the specified section.
    /// If no section is specified, returns the entire file.
    ///
    /// # Arguments
    /// * `filename` - Path to library file
    /// * `section` - Optional section name to extract
    ///
    /// # Returns
    /// The section contents, or an error if not found
    pub fn process_lib(
        &mut self,
        filename: &str,
        section: Option<&str>,
    ) -> Result<String, ParseError> {
        finish_non_aborting_parse(self.process_lib_with_abort(filename, section, &NoAbort))
    }

    /// Process a library directive with cooperative cancellation.
    pub fn process_lib_with_abort(
        &mut self,
        filename: &str,
        section: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.begin_source_operation();
        let owner = self.base_dir.join("__rspice_include_owner__");
        self.process_lib_from_with_abort(&owner, filename, section, abort)
    }

    /// Materialize one listed root source, optionally selecting an inline
    /// `.lib` section, using only the sealed bundle.
    pub fn process_sealed_root(
        &mut self,
        root_path: &Path,
        section: Option<&str>,
    ) -> Result<String, ParseError> {
        finish_non_aborting_parse(self.process_sealed_root_with_abort(root_path, section, &NoAbort))
    }

    /// Materialize one sealed root with cooperative cancellation.
    pub fn process_sealed_root_with_abort(
        &mut self,
        root_path: &Path,
        section: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.process_sealed_root_mapped_with_abort(root_path, section, abort)
            .map(|expanded| expanded.render())
    }

    /// [`Self::process_sealed_root`], and every Verilog-A source directive the
    /// materialized cards carry, each with the file and line that wrote it.
    ///
    /// A directive names its source relative to the file that wrote it, and
    /// once includes are expanded into the cards nothing in them says which
    /// file that was. Resolving a directive through the bundle's edges needs
    /// that owner. Only what the selection read is returned: a directive in a
    /// section nothing selected is not part of the cards and is not listed.
    pub fn process_sealed_root_reading_veriloga(
        &mut self,
        root_path: &Path,
        section: Option<&str>,
    ) -> Result<(String, Vec<super::VerilogAInclude>), ParseError> {
        let expanded = finish_non_aborting_parse(
            self.process_sealed_root_mapped_with_abort(root_path, section, &NoAbort),
        )?;
        let veriloga = expanded
            .items
            .iter()
            .filter_map(|item| match item {
                ExpandedSourceItem::Line { text, origin } => {
                    super::parse_veriloga_source_directive(text).map(|mut include| {
                        include.origin = origin.clone();
                        include
                    })
                }
                _ => None,
            })
            .collect();
        Ok((expanded.render(), veriloga))
    }

    fn process_sealed_root_mapped_with_abort(
        &mut self,
        root_path: &Path,
        section: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<ExpandedSource, ParseWithAbortError> {
        self.begin_source_operation();
        ensure_parse_not_aborted(abort)?;
        let sources = self
            .sealed_sources
            .as_ref()
            .ok_or_else(|| ParseError::Syntax {
                line: 0,
                message: "process_sealed_root requires a sealed source bundle".to_owned(),
            })
            .map_err(ParseWithAbortError::from)?;
        let canonical = sources
            .canonical_member(root_path)
            .ok_or_else(|| ParseError::Syntax {
                line: 0,
                message: format!(
                    "Model root is not present in the verified source bundle: {}",
                    root_path.display()
                ),
            })
            .map_err(ParseWithAbortError::from)?;
        let key = IncludeKey::new(canonical.clone(), section);
        self.enter_include(&key)
            .map_err(ParseWithAbortError::from)?;

        let result = (|| {
            let content =
                self.read_source_with_abort(&canonical, &canonical.display().to_string(), abort)?;
            let source = self.prepared_source(&canonical, content, abort)?;
            let expanded = self.expand_content_from_mapped_with_abort(
                &source,
                &canonical,
                section,
                section.is_some(),
                true,
                abort,
            )?;
            let lines = expanded.items.iter().filter_map(|item| match item {
                ExpandedSourceItem::Line { text, .. } => Some(text.as_str()),
                _ => None,
            });
            for (line_index, line) in lines.enumerate() {
                poll_parse_abort(abort, line_index)?;
                if parse_include_directive(line).is_some() || parse_lib_directive(line).is_some() {
                    return Err(ParseWithAbortError::from(ParseError::Syntax {
                        line: line_index + 1,
                        message: format!(
                            "{}: sealed model materialization left an unresolved include/library directive: {}",
                            display_source_path(&canonical),
                            line.trim()
                        ),
                    }));
                }
            }
            ensure_parse_not_aborted(abort)?;
            Ok(expanded)
        })();

        self.leave_include(&key);
        result
    }

    /// Read the model library `root`, whose text is `root_text`, as a run
    /// reads it: once with no section selected, as `.include` reads it, and
    /// once for each section the file defines, as `.lib root section` reads
    /// it. A `.lib` naming another section of the same file is followed like
    /// any other; only a section that reaches itself is circular.
    ///
    /// Every source is read and prepared once for the whole reading. A
    /// failure in one selection is that selection's; only cancellation, or a
    /// root the reading cannot start from, stops it.
    pub(crate) fn read_library_with_abort(
        &mut self,
        root: &Path,
        root_text: Arc<str>,
        abort: &dyn AbortSignal,
    ) -> Result<LibraryReading, ParseWithAbortError> {
        self.begin_source_operation();
        ensure_parse_not_aborted(abort)?;
        let canonical = match &self.sealed_sources {
            Some(sources) => sources
                .canonical_member(root)
                .ok_or_else(|| ParseError::Syntax {
                    line: 0,
                    message: format!(
                        "Model root is not present in the verified source bundle: {}",
                        root.display()
                    ),
                })
                .map_err(ParseWithAbortError::from)?,
            None => root.to_path_buf(),
        };
        {
            let cache = self
                .source_cache
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.retained_bytes = root_text.len();
            cache
                .sources
                .insert(canonical.clone(), Arc::clone(&root_text));
        }
        let source = self.prepared_source(&canonical, root_text, abort)?;
        let sections = self.defined_sections(&source);
        let mut selections = Vec::with_capacity(sections.len() + 1);
        for section in std::iter::once(None).chain(sections.into_iter().map(Some)) {
            let key = IncludeKey::new(canonical.clone(), section.as_deref());
            let read = match self.enter_include(&key) {
                Ok(()) => {
                    let read = self.expand_content_from_mapped_with_abort(
                        &source,
                        &canonical,
                        section.as_deref(),
                        section.is_some(),
                        true,
                        abort,
                    );
                    self.leave_include(&key);
                    read
                }
                Err(error) => Err(error.into()),
            };
            match read {
                Err(ParseWithAbortError::Aborted) => return Err(ParseWithAbortError::Aborted),
                Err(ParseWithAbortError::Parse(error)) => selections.push((section, Err(error))),
                Ok(expanded) => selections.push((section, Ok(expanded))),
            }
        }
        Ok(LibraryReading { selections })
    }

    /// The sections a `.lib` card can select in `source`: its outermost
    /// `.lib name` ... `.endl` blocks, each name once, as first spelled. A
    /// section inside another is read only with it, so it is not one of them.
    fn defined_sections(&self, source: &PreparedSource) -> Vec<String> {
        let mut depth = 0usize;
        let mut names = Vec::<String>::new();
        for &index in &source.section_cards {
            let line = source.text[source.lines[index].clone()].trim();
            if split_directive(line)
                .is_some_and(|(directive, _)| directive.eq_ignore_ascii_case(".endl"))
            {
                depth = depth.saturating_sub(1);
                continue;
            }
            if self.expression_dialect != ExpressionDialect::Xyce
                && library_file_include(line).is_some()
            {
                continue;
            }
            if let Some((name, None)) = lib_directive_parts(line) {
                if depth == 0 && !names.iter().any(|known| known.eq_ignore_ascii_case(&name)) {
                    names.push(name);
                }
                depth += 1;
            }
        }
        names
    }

    /// Recursively expand `.INCLUDE` and `.LIB` directives in raw content.
    pub fn expand_content(
        &mut self,
        content: &str,
        current_path: &Path,
    ) -> Result<String, ParseError> {
        finish_non_aborting_parse(self.expand_content_with_abort(content, current_path, &NoAbort))
    }

    /// Expand as [`Self::expand_content`] does, offering each expanded line
    /// to `rewrite` with the file and line that wrote it; a line `rewrite`
    /// returns text for is replaced by that text. The expanded text alone
    /// cannot say which file wrote a line, so a caller that sealed a directive
    /// written in an included file rewrites it here, where it stands.
    ///
    /// The text is a deck in its own right, read again without its path, so
    /// a native Spectre root, which has no title line, is given its title as
    /// its first line: read that way, the text reads as the root reads with
    /// its path, and no statement is taken for a title. An included file that
    /// changes the input profile needs a source-aware parse. Refuse to turn
    /// its local option into a global one in an executable text snapshot.
    pub fn expand_content_rewriting(
        &mut self,
        content: &str,
        current_path: &Path,
        rewrite: &mut dyn FnMut(&NetlistSourceLocation, &str) -> Option<String>,
    ) -> Result<String, ParseError> {
        finish_non_aborting_parse(self.expand_content_rewriting_with_abort(
            content,
            current_path,
            rewrite,
            &NoAbort,
        ))
    }

    /// [`Self::expand_content_rewriting`] with cooperative cancellation.
    pub fn expand_content_rewriting_with_abort(
        &mut self,
        content: &str,
        current_path: &Path,
        rewrite: &mut dyn FnMut(&NetlistSourceLocation, &str) -> Option<String>,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.expand_content_rewriting_into(content, current_path, rewrite, None, abort)
    }

    /// [`Self::expand_content_rewriting_with_abort`], with the file and line
    /// that wrote each line of the expanded text.
    pub fn expand_content_rewriting_with_line_map_and_abort(
        &mut self,
        content: &str,
        current_path: &Path,
        rewrite: &mut dyn FnMut(&NetlistSourceLocation, &str) -> Option<String>,
        abort: &dyn AbortSignal,
    ) -> Result<(String, ExpandedLineMap), ParseWithAbortError> {
        let mut lines = ExpandedLineMap::default();
        let expanded = self.expand_content_rewriting_into(
            content,
            current_path,
            rewrite,
            Some(&mut lines),
            abort,
        )?;
        Ok((expanded, lines))
    }

    fn expand_content_rewriting_into(
        &mut self,
        content: &str,
        current_path: &Path,
        rewrite: &mut dyn FnMut(&NetlistSourceLocation, &str) -> Option<String>,
        mut lines: Option<&mut ExpandedLineMap>,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.resolved_dependencies.clear();
        let expanded = self.expand_content_mapped_with_abort(content, current_path, abort)?;
        let mut output = String::with_capacity(expanded.rendered_bytes);
        if let Some(title) = expanded.implicit_title() {
            // The title stands before the root's first line, as line 0.
            output.push_str(title);
            output.push('\n');
            if let Some(lines) = lines.as_deref_mut() {
                lines.push(&NetlistSourceLocation::in_file(current_path, 0));
            }
        }
        let mut root = None;
        for item in &expanded.items {
            if let ExpandedSourceItem::EnterSource { path, declaration } = item {
                if let Some(root) = root {
                    if let Some(declaration) = declaration {
                        declaration.check_text_expansion(root, path)?;
                    }
                } else {
                    root = Some(declaration.unwrap_or_default());
                }
            }
            if let ExpandedSourceItem::Line { text, origin } = item {
                let rewritten = rewrite(origin, text);
                let text = rewritten.as_deref().unwrap_or(text);
                output.push_str(text);
                output.push('\n');
                if let Some(lines) = lines.as_deref_mut() {
                    // A line rewritten into several is written, every line
                    // of it, where the line it replaces was.
                    for _ in 0..text.matches('\n').count() + 1 {
                        lines.push(origin);
                    }
                }
            }
        }
        Ok(output)
    }

    /// Recursively expand `.INCLUDE` and `.LIB` directives with cooperative
    /// cancellation.
    pub fn expand_content_with_abort(
        &mut self,
        content: &str,
        current_path: &Path,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.resolved_dependencies.clear();
        self.expand_content_mapped_with_abort(content, current_path, abort)
            .map(|expanded| expanded.render())
    }

    /// Recursively expand includes while preserving exact source ownership.
    pub(crate) fn expand_content_mapped_with_abort(
        &mut self,
        content: &str,
        current_path: &Path,
        abort: &dyn AbortSignal,
    ) -> Result<ExpandedSource, ParseWithAbortError> {
        self.begin_source_operation();
        let native_spectre = super::spectre_adapter::is_spectre_source(current_path, content);
        let source = PreparedSource::new(current_path, Arc::from(content), abort)?;
        let mut expanded = self.expand_content_from_mapped_with_abort(
            &source,
            current_path,
            None,
            false,
            false,
            abort,
        )?;
        if native_spectre {
            expanded.set_implicit_title(format!("Spectre source: {}", current_path.display()));
        }
        Ok(expanded)
    }

    /// Resolve a filename to an absolute path, recording the chain walked.
    ///
    /// The chain is walked to its end even after a candidate wins, so a caller
    /// can see that a second file of the same relative name sits behind the
    /// one the deck actually gets. Candidates that name the same file (the
    /// including-file, top-level and execution directories are usually one
    /// directory) are collapsed to their earliest stage, so an ordinary deck
    /// never reports itself as shadowed.
    pub(crate) fn resolve_include_from_with_abort(
        &self,
        owner_path: &Path,
        filename: &str,
        abort: &dyn AbortSignal,
    ) -> Result<IncludeResolution, ParseWithAbortError> {
        self.resolve_source_from_with_abort(owner_path, filename, abort)
    }

    /// Resolve a Verilog-A source directive through the chain `.include` walks.
    ///
    /// `.va`, `.veriloga`, `.hdl`, `.vams`, `.verilog` and `.ahdl_include` —
    /// and the Spectre `ahdl_include` that lowers to `.veriloga` — all arrive here, so a model
    /// file named beside its deck is found from any working directory and an
    /// included file names its models beside itself. The resolved path is what
    /// the builder keys its compiled-module cache on, so two decks that each
    /// write `.va "d.va"` name two records rather than one.
    pub(crate) fn resolve_verilog_source_from_with_abort(
        &self,
        owner_path: &Path,
        filename: &str,
        abort: &dyn AbortSignal,
    ) -> Result<IncludeResolution, ParseWithAbortError> {
        self.resolve_source_from_with_abort(owner_path, filename, abort)
    }

    /// Read the Verilog-A source a directive on line `directive_line` of
    /// `owner_path` names: resolved through the chain `.include` walks from
    /// that file, and read and decoded as an include is, under the same
    /// dependency budget.
    ///
    /// The edge is recorded among [`Self::resolved_dependencies`] beside the
    /// includes, so a caller that seals a deck's Verilog-A sources by content
    /// holds the exact bytes it sealed and can ask later whether the host
    /// still gives them.
    pub fn read_verilog_source_with_abort(
        &mut self,
        owner_path: &Path,
        directive_line: usize,
        filename: &str,
        abort: &dyn AbortSignal,
    ) -> Result<ResolvedIncludeDependency, ParseWithAbortError> {
        let resolution =
            self.resolve_verilog_source_from_with_abort(owner_path, filename, abort)?;
        let path = resolution.resolved().to_path_buf();
        let canonical = if self.sealed_sources.is_some() {
            path.clone()
        } else {
            path.canonicalize().unwrap_or_else(|_| path.clone())
        };
        let source = self.read_source_with_abort(&canonical, filename, abort)?;
        let dependency = ResolvedIncludeDependency {
            owner_path: owner_path.to_path_buf(),
            directive_line,
            requested_path: filename.to_owned(),
            resolved_path: canonical,
            selected_section: None,
            source,
            resolution,
        };
        self.resolved_dependencies.push(dependency.clone());
        Ok(dependency)
    }

    /// Whether this processor resolves only from an authenticated bundle.
    pub(crate) const fn is_sealed(&self) -> bool {
        self.sealed_sources.is_some()
    }

    /// Lend a host processor an open tab's text before expanding the root.
    /// Includes still walk the normal search chain, including nested .lib
    /// sections. Only the read of the matching canonical file changes.
    pub fn add_editor_source(&mut self, path: &Path, text: Arc<str>) {
        if self.sealed_sources.is_none() {
            self.editor_sources
                .insert(lexically_normalize_path(path), text.clone());
            if let Ok(path) = path.canonicalize() {
                self.editor_sources.insert(path, text);
            }
        }
    }

    fn editor_source(&self, path: &Path) -> Option<&Arc<str>> {
        if self.editor_sources.is_empty() {
            return None;
        }
        self.editor_sources
            .get(path)
            .or_else(|| self.editor_sources.get(&lexically_normalize_path(path)))
    }

    /// The one chain every external source directive walks:
    /// `.include`/`.inc`/`.lib` and the Verilog-A source directives (`.va`,
    /// `.veriloga`, `.hdl`, `.vams`, `.verilog`, `.ahdl_include`, and the
    /// Spectre `ahdl_include` that lowers to them), so a deck can never
    /// disagree with itself about what a relative path means. A file found
    /// nowhere is [`ParseError::SourceNotFound`], naming each folder looked
    /// in once.
    fn resolve_source_from_with_abort(
        &self,
        owner_path: &Path,
        filename: &str,
        abort: &dyn AbortSignal,
    ) -> Result<IncludeResolution, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        // Remove quotes if present
        let clean_name = filename.trim_matches('"').trim_matches('\'');
        let path = Path::new(clean_name);

        if let Some(sources) = &self.sealed_sources {
            return sources
                .resolve_edge(owner_path, clean_name)
                .map(|resolved| IncludeResolution::won(IncludeSearchStage::SealedEdge, resolved))
                .map_err(ParseWithAbortError::from);
        }

        let base_dir = owner_path.parent().unwrap_or(Path::new("."));

        if let Some(relative_to_execution_dir) = windows_drive_relative_suffix(clean_name) {
            let relative = spice_relative_path(relative_to_execution_dir);
            let candidate = self.base_dir.join(relative);
            if candidate.exists() || self.editor_source(&candidate).is_some() {
                return Ok(IncludeResolution::won(
                    IncludeSearchStage::DriveRelative,
                    candidate,
                ));
            }
            return Err(ParseError::SourceNotFound {
                origin: None,
                requested: clean_name.to_owned(),
                looked_in: vec![describe_folder(&self.base_dir, &self.base_dir)],
            }
            .into());
        }

        // If absolute, use as-is
        if path.is_absolute() {
            if path.exists() || self.editor_source(path).is_some() {
                return Ok(IncludeResolution::won(
                    IncludeSearchStage::Absolute,
                    path.to_path_buf(),
                ));
            }
            return Err(ParseError::SourceNotFound {
                origin: None,
                requested: clean_name.to_owned(),
                looked_in: Vec::new(),
            }
            .into());
        }

        // Xyce resolves nested include/lib paths relative to the including file
        // first, then falls back to the top-level netlist directory, then the
        // execution directory, then the configured search paths, then the
        // conventional library directories beside the including file.
        let relative_path = spice_relative_path(clean_name);
        let mut chain = Vec::with_capacity(7 + self.lib_paths.len());
        chain.push((IncludeSearchStage::IncludingFile, base_dir.to_path_buf()));
        if !self.explicit_search_paths_only {
            chain.push((IncludeSearchStage::TopLevel, self.base_dir.clone()));
            chain.push((IncludeSearchStage::Execution, self.execution_dir.clone()));
        }
        for (index, lib_path) in self.lib_paths.iter().enumerate() {
            chain.push((IncludeSearchStage::LibraryPath(index), lib_path.clone()));
        }
        if !self.explicit_search_paths_only {
            for common in CONVENTIONAL_LIBRARY_DIRECTORIES {
                chain.push((
                    IncludeSearchStage::Conventional(common),
                    base_dir.join(common),
                ));
            }
        }
        let mut seen = HashSet::new();
        let mut tried = Vec::with_capacity(chain.len());
        let mut looked_in = Vec::with_capacity(chain.len());
        let mut winner = None;
        for (index, (stage, folder)) in chain.into_iter().enumerate() {
            poll_parse_abort(abort, index)?;
            let candidate = folder.join(&relative_path);
            if !seen.insert(lexically_normalize_path(&candidate)) {
                continue;
            }
            let exists = candidate.exists() || self.editor_source(&candidate).is_some();
            if exists && winner.is_none() {
                winner = Some((stage, candidate.clone()));
            }
            let place = describe_folder(&folder, &self.base_dir);
            if !looked_in.contains(&place) {
                looked_in.push(place);
            }
            tried.push(IncludeSearchCandidate {
                stage,
                path: candidate,
                exists,
            });
        }

        let Some((stage, resolved)) = winner else {
            return Err(ParseError::SourceNotFound {
                origin: None,
                requested: clean_name.to_owned(),
                looked_in,
            }
            .into());
        };
        Ok(IncludeResolution {
            resolved,
            stage,
            tried,
        })
    }

    /// Resolve a dependency using Xyce's execution-directory-only rule.
    ///
    /// `.INITCOND FILE` is opened directly by Xyce and does not inherit the
    /// including source's directory or model-library search paths. In sealed
    /// mode the top-level source identity owns an authenticated edge to the
    /// resource that represents the execution-directory decision.
    pub(crate) fn resolve_execution_path_with_abort(
        &self,
        top_level_path: &Path,
        filename: &str,
        abort: &dyn AbortSignal,
    ) -> Result<PathBuf, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        let clean_name = filename.trim_matches('"').trim_matches('\'');
        if let Some(sources) = &self.sealed_sources {
            return sources
                .resolve_edge(top_level_path, clean_name)
                .map_err(ParseWithAbortError::from);
        }

        let path = source_path_literal_to_host_path(clean_name);
        let candidate = if path.is_absolute() {
            path
        } else if let Some(relative) = windows_drive_relative_suffix(clean_name) {
            self.execution_dir.join(spice_relative_path(relative))
        } else {
            self.execution_dir.join(path)
        };
        if candidate.exists() {
            Ok(candidate)
        } else {
            Err(ParseError::Syntax {
                line: 0,
                message: format!(
                    "Execution-directory dependency not found: {} (searched {})",
                    clean_name,
                    self.execution_dir.display()
                ),
            }
            .into())
        }
    }

    /// Resolve a file a deck names from the deck's own folder, as LTspice
    /// opens a `.LOADBIAS` file: no library search path and no execution
    /// directory. In sealed mode the deck owns an authenticated edge to it.
    pub(crate) fn resolve_deck_relative_path_with_abort(
        &self,
        deck: &Path,
        filename: &str,
        abort: &dyn AbortSignal,
    ) -> Result<PathBuf, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        let clean_name = filename.trim_matches('"').trim_matches('\'');
        if let Some(sources) = &self.sealed_sources {
            return sources
                .resolve_edge(deck, clean_name)
                .map_err(ParseWithAbortError::from);
        }
        let path = source_path_literal_to_host_path(clean_name);
        let folder = deck.parent().unwrap_or_else(|| Path::new("."));
        let candidate = if path.is_absolute() {
            path
        } else if let Some(relative) = windows_drive_relative_suffix(clean_name) {
            folder.join(spice_relative_path(relative))
        } else {
            folder.join(path)
        };
        if candidate.is_file() {
            Ok(candidate)
        } else {
            Err(ParseError::Syntax {
                line: 0,
                message: format!(
                    "{} is not in the deck's folder {}",
                    clean_name,
                    folder.display()
                ),
            }
            .into())
        }
    }

    pub(crate) fn read_source_with_abort(
        &self,
        path: &Path,
        requested_name: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Arc<str>, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        let mut cache = self
            .source_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(content) = cache.sources.get(path) {
            return Ok(Arc::clone(content));
        }
        if self.sealed_sources.is_some() || self.editor_source(path).is_some() {
            let content = self
                .sealed_sources
                .as_ref()
                .map_or_else(
                    || self.editor_source(path).cloned(),
                    |sources| sources.content(path),
                )
                .ok_or_else(|| ParseError::Syntax {
                    line: 0,
                    message: format!(
                        "Dependency is not present in the verified sealed source bundle: '{}'",
                        display_source_path(path)
                    ),
                })
                .map_err(ParseWithAbortError::from)?;
            let retained_bytes = cache.retained_bytes.saturating_add(content.len());
            ResourceLimitError::ensure(
                ResourceKind::DependencySourceBytes,
                retained_bytes,
                self.resource_limits.max_dependency_source_bytes,
            )
            .map_err(ParseError::from)?;
            cache.retained_bytes = retained_bytes;
            cache
                .sources
                .insert(path.to_path_buf(), Arc::clone(&content));
            ensure_parse_not_aborted(abort)?;
            return Ok(content);
        }

        read_file_with_encoding_limited_with_abort(
            path,
            ResourceKind::DependencySourceBytes,
            cache.retained_bytes,
            self.resource_limits.max_dependency_source_bytes,
            abort,
        )
        .map(|(source, retained_bytes)| {
            let content = Arc::<str>::from(source);
            cache.retained_bytes = cache.retained_bytes.saturating_add(retained_bytes);
            cache
                .sources
                .insert(path.to_path_buf(), Arc::clone(&content));
            content
        })
        .map_err(|error| {
            map_abort_parse_error(error, |error| match error {
                error @ ParseError::ResourceLimit(_) => error,
                error => ParseError::Syntax {
                    line: 0,
                    message: format!("Failed to include '{}': {error}", requested_name),
                },
            })
        })
    }

    fn process_include_from_with_abort(
        &mut self,
        owner_path: &Path,
        filename: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.process_include_from_with_selection_and_abort(owner_path, 0, filename, None, abort)
    }

    fn process_include_from_with_selection_and_abort(
        &mut self,
        owner_path: &Path,
        directive_line: usize,
        filename: &str,
        selected_section: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.process_include_from_with_selection_mapped_and_abort(
            owner_path,
            directive_line,
            filename,
            selected_section,
            abort,
        )
        .map(|expanded| expanded.render())
    }

    fn process_include_from_with_selection_mapped_and_abort(
        &mut self,
        owner_path: &Path,
        directive_line: usize,
        filename: &str,
        selected_section: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<ExpandedSource, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        let resolution = self.resolve_include_from_with_abort(owner_path, filename, abort)?;
        let path = resolution.resolved().to_path_buf();
        let canonical = if self.sealed_sources.is_some() {
            path.clone()
        } else {
            path.canonicalize().unwrap_or_else(|_| path.clone())
        };
        let key = IncludeKey::new(canonical.clone(), None);
        self.enter_include(&key)
            .map_err(ParseWithAbortError::from)?;

        let result = (|| {
            let content = self.read_source_with_abort(&canonical, filename, abort)?;
            self.resolved_dependencies.push(ResolvedIncludeDependency {
                owner_path: owner_path.to_path_buf(),
                directive_line,
                requested_path: filename.to_owned(),
                resolved_path: canonical.clone(),
                selected_section: selected_section.map(str::to_owned),
                source: Arc::clone(&content),
                resolution: resolution.clone(),
            });
            let source = self.prepared_source(&canonical, content, abort)?;
            self.expand_content_from_mapped_with_abort(
                &source,
                &canonical,
                selected_section,
                false,
                true,
                abort,
            )
        })();

        self.leave_include(&key);
        result
    }

    fn process_lib_from_with_abort(
        &mut self,
        owner_path: &Path,
        filename: &str,
        section: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.process_lib_from_mapped_with_abort(owner_path, 0, filename, section, abort)
            .map(|expanded| expanded.render())
    }

    fn process_lib_from_mapped_with_abort(
        &mut self,
        owner_path: &Path,
        directive_line: usize,
        filename: &str,
        section: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<ExpandedSource, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        let resolution = self.resolve_include_from_with_abort(owner_path, filename, abort)?;
        let path = resolution.resolved().to_path_buf();
        let canonical = if self.sealed_sources.is_some() {
            path.clone()
        } else {
            path.canonicalize().unwrap_or_else(|_| path.clone())
        };
        let key = IncludeKey::new(canonical.clone(), section);
        self.enter_include(&key)
            .map_err(ParseWithAbortError::from)?;

        let result = (|| {
            let content = self.read_source_with_abort(&canonical, filename, abort)?;
            self.resolved_dependencies.push(ResolvedIncludeDependency {
                owner_path: owner_path.to_path_buf(),
                directive_line,
                requested_path: filename.to_owned(),
                resolved_path: canonical.clone(),
                selected_section: section.map(str::to_owned),
                source: Arc::clone(&content),
                resolution: resolution.clone(),
            });
            let source = self.prepared_source(&canonical, content, abort)?;
            self.expand_content_from_mapped_with_abort(
                &source,
                &canonical,
                section,
                section.is_some(),
                true,
                abort,
            )
        })();

        self.leave_include(&key);
        result
    }

    /// Expand `source`, naming every file its lines name that could not be
    /// read, each at its own line, as Spectre's and ADS's checkers do: a
    /// missing file stops nothing after it being read. A failure met after
    /// one is left for the next read, as it was when the first stopped it.
    fn expand_content_from_mapped_with_abort(
        &mut self,
        source: &PreparedSource,
        current_path: &Path,
        selected_section: Option<&str>,
        require_selected_section: bool,
        strip_end_cards: bool,
        abort: &dyn AbortSignal,
    ) -> Result<ExpandedSource, ParseWithAbortError> {
        use super::parser::dialect;
        let declaration = if source.may_declare {
            let selected = if source.section_cards.is_empty() {
                std::borrow::Cow::Borrowed(source.text.as_ref())
            } else {
                read_library_sections(&source.text, selected_section.as_slice())?.0
            };
            let body_start = usize::from(
                !strip_end_cards && !self.read_as_include && source.spectre_names.is_none(),
            );
            dialect::declaration(&selected.lines().collect::<Vec<_>>(), body_start, abort).map_err(
                |error| {
                    map_abort_parse_error(error, |error| match error {
                        ParseError::Syntax { line, message } => ParseError::Syntax {
                            line,
                            message: format!(
                                "{}:{line}: {message}",
                                display_source_path(current_path)
                            ),
                        },
                        other => other,
                    })
                },
            )?
        } else {
            None
        };
        let previous = self.expression_dialect;
        let override_dialect = if strip_end_cards {
            None
        } else {
            self.caller_dialect
        };
        if let Some(dialect) = override_dialect.or(declaration
            .and_then(|d| d.profile)
            .map(super::SpiceInputProfile::dialect))
        {
            self.expression_dialect = dialect::expression_dialect(dialect);
        }
        let mut missing = Vec::new();
        let expanded = self.expand_lines_noting_missing(
            source,
            declaration,
            current_path,
            selected_section,
            require_selected_section,
            strip_end_cards,
            &mut missing,
            abort,
        );
        self.expression_dialect = previous;
        if missing.is_empty() || matches!(expanded, Err(ParseWithAbortError::Aborted)) {
            return expanded;
        }
        Err(if missing.len() == 1 {
            missing.remove(0)
        } else {
            ParseError::MissingSources(missing)
        }
        .into())
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_lines_noting_missing(
        &mut self,
        source: &PreparedSource,
        declaration: Option<super::parser::dialect::Declaration>,
        current_path: &Path,
        selected_section: Option<&str>,
        require_selected_section: bool,
        strip_end_cards: bool,
        missing: &mut Vec<ParseError>,
        abort: &dyn AbortSignal,
    ) -> Result<ExpandedSource, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        if let Some(names) = &source.spectre_names {
            self.spectre_names
                .merge(names.clone(), selected_section)
                .map_err(|error| spectre_adaptation_error(current_path, error))?;
        }
        let content = source.text.as_ref();
        ResourceLimitError::ensure(
            ResourceKind::ExpandedSourceBytes,
            content.len(),
            self.resource_limits.max_expanded_source_bytes,
        )
        .map_err(ParseError::from)?;
        self.largest_source_bytes = self.largest_source_bytes.max(content.len());
        let mut result = ExpandedSource::default();
        result.items.push(ExpandedSourceItem::EnterSource {
            declaration,
            path: current_path.to_path_buf(),
        });
        let mut inline_sections = InlineLibrarySections::default();
        let mut selected_section_found = selected_section.is_none();
        let source_line_count = source.lines.len();

        let mut next_line = 0;
        while next_line < source_line_count {
            let line_index = if inline_sections.reading() {
                next_line
            } else {
                match source.next_section_card(next_line) {
                    Some(card) => card,
                    None => break,
                }
            };
            next_line = line_index + 1;
            let line = &content[source.lines[line_index].clone()];
            poll_parse_abort(abort, line_index)?;
            poll_parse_text(abort, line)?;
            let line_number = line_index + 1;
            // A comment may spell a path. Preserve its source location but
            // never resolve or open that path while expanding includes.
            if self.expression_dialect == ExpressionDialect::Xyce
                && super::parser::xyce_physical_line_is_comment(line)
            {
                if inline_sections.reading() {
                    result.push_limited(
                        ExpandedSourceItem::Line {
                            text: line.to_owned(),
                            origin: NetlistSourceLocation::in_file(current_path, line_number),
                        },
                        self.resource_limits.max_expanded_source_bytes,
                    )?;
                }
                continue;
            }
            let trimmed = line.trim();
            // Every card this expansion acts on is a dot card, so a model
            // library's parameter and continuation lines skip those checks.
            let dot_card = trimmed.starts_with('.');

            // QSPICE and LTspice include the file a one-argument `.lib`
            // names whole. Xyce reads every one-argument `.lib` as the start
            // of a library section, so its BUG 387 certification deck fails
            // on the missing `.ENDL`; a deck read under Xyce's rules keeps
            // that meaning.
            let whole_file_lib = dot_card
                && self.expression_dialect != ExpressionDialect::Xyce
                && library_file_include(trimmed).is_some();

            if dot_card
                && split_directive(trimmed)
                    .is_some_and(|(directive, _)| directive.eq_ignore_ascii_case(".lib"))
                && !whole_file_lib
            {
                let Some((filename, section)) = lib_directive_parts(trimmed) else {
                    return Err(ParseError::Syntax {
                        line: line_number,
                        message: format!(
                            "{}:{}: malformed .lib directive",
                            display_source_path(current_path),
                            line_number
                        ),
                    }
                    .into());
                };
                if section.is_none() {
                    selected_section_found |=
                        inline_sections.open(filename, line_number, selected_section.as_slice());
                    continue;
                }
                if !inline_sections.reading() {
                    continue;
                }

                let included = self
                    .process_lib_from_mapped_with_abort(
                        current_path,
                        line_number,
                        &filename,
                        section.as_deref(),
                        abort,
                    )
                    .map_err(|error| {
                        map_abort_parse_error(error, |error| {
                            include_error_at(error, current_path, line_number, ".lib")
                        })
                    });
                if let Some(included) = note_missing(included, missing)? {
                    result
                        .append_limited(included, self.resource_limits.max_expanded_source_bytes)?;
                }
                continue;
            }

            if dot_card && let Some(end_name) = parse_endl_directive(trimmed, line_number)? {
                inline_sections.close(
                    end_name.as_deref(),
                    line_number,
                    Some(current_path),
                    &mut result.unread,
                )?;
                continue;
            }

            if !inline_sections.reading() {
                continue;
            }

            if strip_end_cards && self.expression_dialect == ExpressionDialect::Xyce {
                // Xyce stops reading a source at its `.END` and reports any
                // subcircuit the card leaves open (N_IO_CircuitBlock.C).
                if trimmed.eq_ignore_ascii_case(".end") {
                    result.items.push(ExpandedSourceItem::EndCard {
                        origin: NetlistSourceLocation::in_file(current_path, line_number),
                    });
                    break;
                }
            } else if strip_end_cards && super::is_spice_end_card(line, self.expression_dialect) {
                // ngspice turns every `.end` card into a comment as it reads
                // a file and reads on (inp_read in inpcom.c); only the root
                // deck's `.end` closes the circuit.
                result.push_limited(
                    ExpandedSourceItem::Line {
                        text: format!("*{trimmed}"),
                        origin: NetlistSourceLocation::in_file(current_path, line_number),
                    },
                    self.resource_limits.max_expanded_source_bytes,
                )?;
                continue;
            }

            if split_directive(trimmed).is_some_and(|(directive, _)| {
                matches_ignore_ascii_case(directive, &[".include", ".inc", ".incl"])
            }) || whole_file_lib
            {
                let Some(filename) = parse_include_directive(trimmed) else {
                    return Err(ParseError::Syntax {
                        line: line_number,
                        message: format!(
                            "{}:{}: malformed include directive",
                            display_source_path(current_path),
                            line_number
                        ),
                    }
                    .into());
                };
                // SPEF files are parasitic data, not SPICE text: route to
                // the back-annotation pass (`.spef_include`) with the path
                // resolved here, where include search rules apply.
                if filename.to_ascii_lowercase().ends_with(".spef") {
                    if self.sealed_sources.is_some() {
                        return Err(ParseError::Syntax {
                            line: line_number,
                            message: format!(
                                "{}:{}: sealed model materialization cannot defer SPEF dependency '{}'; filesystem-backed parasitic reads are forbidden",
                                display_source_path(current_path),
                                line_number,
                                filename
                            ),
                        }
                        .into());
                    }
                    let resolution = self
                        .resolve_include_from_with_abort(current_path, &filename, abort)
                        .map_err(|error| {
                            map_abort_parse_error(error, |error| {
                                include_error_at(error, current_path, line_number, ".include")
                            })
                        });
                    let Some(resolution) = note_missing(resolution, missing)? else {
                        continue;
                    };
                    let normalized = resolution
                        .resolved()
                        .display()
                        .to_string()
                        .replace('\\', "/");
                    result.push_limited(
                        ExpandedSourceItem::Line {
                            text: format!(".spef_include \"{normalized}\""),
                            origin: NetlistSourceLocation::in_file(current_path, line_number),
                        },
                        self.resource_limits.max_expanded_source_bytes,
                    )?;
                    continue;
                }
                let included = self
                    .process_include_from_with_selection_mapped_and_abort(
                        current_path,
                        line_number,
                        &filename,
                        selected_section,
                        abort,
                    )
                    .map_err(|error| {
                        map_abort_parse_error(error, |error| {
                            include_error_at(error, current_path, line_number, ".include")
                        })
                    });
                if let Some(included) = note_missing(included, missing)? {
                    result
                        .append_limited(included, self.resource_limits.max_expanded_source_bytes)?;
                }
                continue;
            }

            let executable_line = if trimmed.eq_ignore_ascii_case("simulator lang=spice") {
                // Spectre's explicit SPICE interoperability boundary is a
                // presentation directive, not an executable SPICE element.
                // Preserve the physical line while preventing the canonical
                // parser from interpreting its leading `s` as a device card.
                format!(
                    "* RSpice spectre-spice/1 presentation directive: {}",
                    trimmed
                )
            } else {
                line.to_owned()
            };
            result.push_limited(
                ExpandedSourceItem::Line {
                    text: executable_line,
                    origin: NetlistSourceLocation::in_file(current_path, line_number),
                },
                self.resource_limits.max_expanded_source_bytes,
            )?;
        }

        inline_sections.finish()?;

        if require_selected_section && !selected_section_found {
            return Err(ParseError::Syntax {
                line: 0,
                message: format!(
                    "{}: library section '{}' was not found",
                    display_source_path(current_path),
                    selected_section.unwrap_or_default()
                ),
            }
            .into());
        }

        ensure_parse_not_aborted(abort)?;
        result.items.push(ExpandedSourceItem::ExitSource {
            path: current_path.to_path_buf(),
            eof_line: source_line_count + 1,
        });
        Ok(result)
    }

    fn enter_include(&mut self, key: &IncludeKey) -> Result<(), ParseError> {
        ResourceLimitError::ensure(
            ResourceKind::IncludeDepth,
            self.current_depth.saturating_add(1),
            self.resource_limits.max_include_depth,
        )?;

        if !self.active_includes.insert(key.clone()) {
            return Err(ParseError::Syntax {
                line: 0,
                message: format!("Circular include/lib detected: {}", key.describe()),
            });
        }

        self.current_depth += 1;
        Ok(())
    }

    fn leave_include(&mut self, key: &IncludeKey) {
        self.current_depth = self.current_depth.saturating_sub(1);
        self.active_includes.remove(key);
    }

    /// Reset the processor for a new netlist
    pub fn reset(&mut self) {
        self.active_includes.clear();
        self.current_depth = 0;
    }
}

impl Default for IncludeProcessor {
    fn default() -> Self {
        Self::new(Path::new("."))
    }
}

/// Stable identity for a path literal as written in an include or external
/// library directive. The exact verified source text is reused at runtime, so
/// separator normalization is sufficient while preserving case-sensitive host
/// semantics captured by the authenticated edge.
pub fn normalize_source_path_literal(literal: &str) -> Result<String, ParseError> {
    let literal = literal.trim().trim_matches('"').trim_matches('\'');
    if literal.is_empty() {
        return Err(ParseError::Syntax {
            line: 0,
            message: "Include/library path cannot be empty".to_owned(),
        });
    }
    if literal.chars().any(char::is_control) {
        return Err(ParseError::Syntax {
            line: 0,
            message: "Include/library path contains a control character".to_owned(),
        });
    }
    let mut normalized = String::with_capacity(literal.len());
    let mut previous_separator = false;
    for character in literal.chars() {
        let separator = matches!(character, '/' | '\\');
        if separator {
            if !previous_separator || normalized.len() < 2 {
                normalized.push('/');
            }
        } else {
            normalized.push(character);
        }
        previous_separator = separator;
    }
    Ok(normalized)
}

/// What an include read, or nothing when the file it names, or a file that
/// file names in turn, could not be read: each such file is noted in
/// `missing`, located at the line that names it, and the lines after it are
/// still read. Any other failure stops the read.
fn note_missing<T>(
    read: Result<T, ParseWithAbortError>,
    missing: &mut Vec<ParseError>,
) -> Result<Option<T>, ParseWithAbortError> {
    match read {
        Ok(read) => Ok(Some(read)),
        Err(ParseWithAbortError::Parse(ParseError::MissingSources(several))) => {
            missing.extend(several);
            Ok(None)
        }
        Err(ParseWithAbortError::Parse(
            error @ (ParseError::SourceNotFound {
                origin: Some(_), ..
            }
            | ParseError::SourceNotInDeck {
                origin: Some(_), ..
            }),
        )) => {
            missing.push(error);
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn include_error_at(
    error: ParseError,
    source_path: &Path,
    source_line: usize,
    directive: &str,
) -> ParseError {
    let error = match error {
        ParseError::ResourceLimit(_)
        | ParseError::MissingSources(_)
        | ParseError::SourceNotInDeck {
            origin: Some(_), ..
        }
        | ParseError::SourceNotFound {
            origin: Some(_), ..
        } => {
            return error;
        }
        // A file found in none of the folders looked in is said plainly,
        // at the line that names it, however deep the include is.
        ParseError::SourceNotFound {
            origin: None,
            requested,
            looked_in,
        } => {
            return ParseError::SourceNotFound {
                origin: Some(NetlistSourceLocation::in_file(source_path, source_line)),
                requested,
                looked_in,
            };
        }
        // The line that names a file a deck kept as text does not have is
        // where the file is missing, however deep the include is.
        ParseError::SourceNotInDeck {
            origin: None,
            requested,
            outside,
        } => {
            return ParseError::SourceNotInDeck {
                origin: Some(NetlistSourceLocation::in_file(source_path, source_line)),
                requested,
                outside,
            };
        }
        other => other,
    };
    let detail = match error {
        ParseError::Syntax { line, message } if line > 0 => {
            format!("{message} (nested source line {line})")
        }
        ParseError::Syntax { message, .. } => message,
        other => other.to_string(),
    };
    ParseError::Syntax {
        line: source_line,
        message: format!(
            "{}:{}: {directive} resolution failed: {detail}",
            display_source_path(source_path),
            source_line
        ),
    }
}

fn lexically_normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = normalized
                    .components()
                    .next_back()
                    .is_some_and(|last| matches!(last, Component::Normal(_)));
                if can_pop {
                    normalized.pop();
                } else if !path.is_absolute() {
                    normalized.push(component.as_os_str());
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
        }
    }
    normalized
}

fn portable_source_path_identity(path: &Path) -> String {
    let mut identity = lexically_normalize_path(path)
        .to_string_lossy()
        .replace('\\', "/");
    if let Some(unprefixed) = identity.strip_prefix("//?/") {
        identity = if let Some(unc) = unprefixed.strip_prefix("UNC/") {
            format!("//{unc}")
        } else {
            unprefixed.to_owned()
        };
    }
    if is_windows_source_path_literal(&identity) {
        identity.make_ascii_lowercase();
    }
    identity
}

fn is_portable_absolute_source_path(path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }
    let portable = path.to_string_lossy().replace('\\', "/");
    // `Path::is_absolute` follows the current host. A project-owned browser
    // source has a POSIX virtual identity even when the project is inspected
    // or tested on Windows, where `C:\...` is the only natively absolute
    // spelling. Preserve that cross-platform absolute identity explicitly.
    portable.starts_with('/') || is_windows_source_path_literal(&portable)
}

/// Whether portable (`/`-separated) path text is a Windows absolute path: a
/// drive path (`C:/...`) or a UNC share (`//server/share`), with or without a
/// `//?/` or `//./` device prefix.
pub fn is_windows_source_path_literal(path: &str) -> bool {
    let candidate = path
        .strip_prefix("//?/")
        .or_else(|| path.strip_prefix("//./"))
        .unwrap_or(path);
    let candidate = candidate
        .strip_prefix("UNC/")
        .or_else(|| candidate.strip_prefix("unc/"))
        .unwrap_or(candidate);
    let bytes = candidate.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/')
        || (path.starts_with("//")
            && candidate
                .split('/')
                .filter(|component| !component.is_empty())
                .take(2)
                .count()
                == 2)
}

//=============================================================================
// Helper Functions
//=============================================================================

/// Parse an include directive line
///
/// Extracts the filename from `.include`, `.inc`, and `.incl` directives.
/// Handles quote styles and whitespace without accepting longer lookalike
/// directive names.
pub fn parse_include_directive(line: &str) -> Option<String> {
    // `.include r9.inc;c` names `r9.inc`: every dialect ends a card at an
    // unquoted `;`.
    let trimmed = super::parser::strip_semicolon_comment(line).trim();
    let (directive, rest) = split_directive(trimmed)?;
    if directive.eq_ignore_ascii_case(".lib") {
        return library_file_include(trimmed);
    }
    if !matches_ignore_ascii_case(directive, &[".include", ".inc", ".incl"]) {
        return None;
    }
    let rest = rest.trim();

    // Handle quoted paths
    if let Some(quoted) = rest.strip_prefix('"') {
        if let Some(end) = quoted.find('"') {
            return Some(quoted[..end].to_string());
        }
        return None;
    } else if let Some(quoted) = rest.strip_prefix('\'')
        && let Some(end) = quoted.find('\'')
    {
        return Some(quoted[..end].to_string());
    } else if rest.starts_with('\'') {
        return None;
    }

    // Unquoted - take first word
    Some(rest.split_whitespace().next()?.to_string())
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    let mut end = line.len();
    for (index, ch) in line.char_indices() {
        if ch.is_whitespace() {
            end = index;
            break;
        }
    }
    let directive = &line[..end];
    if directive.is_empty() {
        return None;
    }
    Some((directive, &line[end..]))
}

fn matches_ignore_ascii_case(value: &str, accepted: &[&str]) -> bool {
    accepted
        .iter()
        .any(|accepted| value.eq_ignore_ascii_case(accepted))
}

fn windows_drive_relative_suffix(path: &str) -> Option<&str> {
    let bytes = path.as_bytes();
    if bytes.len() < 3 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    if matches!(bytes[2], b'/' | b'\\') {
        return None;
    }
    Some(&path[2..])
}

/// Parse a lib directive line
///
/// Returns (filename, optional_section)
pub fn parse_lib_directive(line: &str) -> Option<(String, Option<String>)> {
    let trimmed = super::parser::strip_semicolon_comment(line).trim();
    let (directive, _) = split_directive(trimmed)?;
    if !directive.eq_ignore_ascii_case(".lib") || library_file_include(trimmed).is_some() {
        return None;
    }
    lib_directive_parts(trimmed)
}

/// The file and optional section of a `.lib` card, reading a one-argument
/// card as a section start whatever its argument looks like.
fn lib_directive_parts(line: &str) -> Option<(String, Option<String>)> {
    let trimmed = super::parser::strip_semicolon_comment(line).trim();
    let (_, rest) = split_directive(trimmed)?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }

    let (filename, remainder) = if let Some(quote) = rest
        .chars()
        .next()
        .filter(|character| matches!(character, '"' | '\''))
    {
        let quoted = &rest[quote.len_utf8()..];
        let end = quoted.find(quote)?;
        (
            quoted[..end].to_owned(),
            quoted[end + quote.len_utf8()..].trim(),
        )
    } else {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        (rest[..end].to_owned(), rest[end..].trim())
    };
    if filename.is_empty() {
        return None;
    }

    let section = remainder
        .split_whitespace()
        .next()
        .map(|section| unquote_section_name(section).to_owned());

    Some((filename, section))
}

/// The extensions a SPICE or Spectre model source is written under,
/// lowercase. Vendors ship SPICE models as `.lib` (Infineon, TI, onsemi,
/// Analog Devices), `.txt` (onsemi, Nexperia), `.cir`, `.sub` and `.mod`
/// (Analog Devices, TI), `.301` (TI's older PSpice macromodels, as
/// `TL072.301`), `.prm` (the older discretes of NXP, now Nexperia's),
/// `.model`, `.sp`, `.spi`, `.spice`, `.inc` and `.ckt`; the GF180MCU kit
/// ships its own as `.ngspice`, and Spectre's are `.scs`. LTspice keeps its
/// own cards in `standard.bjt`, `.dio`, `.jft` and `.mos`, the PTM cards are
/// `.pm`, and some vendors write `.mdl`. This is the one list of
/// them: the pickers, the folders and a drop all read it.
pub const MODEL_SOURCE_EXTENSIONS: &[&str] = &[
    "lib", "sub", "mod", "model", "mdl", "cir", "sp", "spi", "spice", "ngspice", "inc", "txt",
    "ckt", "301", "prm", "scs", "pm", "bjt", "dio", "jft", "mos",
];

/// The file a one-argument `.lib` card includes whole, LTspice's
/// `.lib UniversalOpAmp2.lib`. The argument names a file when it carries a
/// path or a model-source extension, which no section name does; any other
/// one-argument card opens a section.
fn library_file_include(card: &str) -> Option<String> {
    let card = super::parser::strip_semicolon_comment(card).trim();
    let (directive, rest) = split_directive(card)?;
    if !directive.eq_ignore_ascii_case(".lib") {
        return None;
    }
    let rest = rest.trim();
    let (argument, remainder) = match rest.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let quoted = &rest[1..];
            let end = quoted.find(quote)?;
            (&quoted[..end], &quoted[end + 1..])
        }
        _ => {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        }
    };
    let names_file = argument.contains(['/', '\\'])
        || Path::new(argument)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                MODEL_SOURCE_EXTENSIONS
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            });
    (names_file && remainder.trim().is_empty()).then(|| argument.to_owned())
}

/// A `.lib`/`.endl` section name without the quotes around it. ngspice skips
/// quote characters around both the file and the section name
/// (expand_section_ref in inpcom.c), so `.lib models.lib 'tt'` selects `tt`.
fn unquote_section_name(name: &str) -> &str {
    name.trim_matches(|character| matches!(character, '\'' | '"'))
}

fn parse_endl_directive(
    line: &str,
    line_number: usize,
) -> Result<Option<Option<String>>, ParseError> {
    let Some((directive, rest)) = split_directive(line.trim()) else {
        return Ok(None);
    };
    if !directive.eq_ignore_ascii_case(".endl") {
        return Ok(None);
    }

    let fields = rest.split_whitespace().collect::<Vec<_>>();
    if fields.len() > 1 {
        log::warn!(
            ".ENDL at line {line_number} has extraneous fields after the section name; ignoring them"
        );
    }
    Ok(Some(
        fields
            .first()
            .map(|name| unquote_section_name(name).to_string()),
    ))
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn include_expansion_aborts_after_multiple_mid_stream_polls() {
        let mut source = String::from("include cancellation fixture\n");
        for index in 0..1_024 {
            source.push_str(&format!("R{index} n{index} 0 1k\n"));
        }
        let abort = crate::abort_signal::CountingAbort::new(8);
        let mut processor = IncludeProcessor::new(Path::new("fixture.cir"));

        let result = processor.expand_content_with_abort(&source, Path::new("fixture.cir"), &abort);

        assert!(matches!(result, Err(ParseWithAbortError::Aborted)));
        assert!(
            abort.count() > 8,
            "abort must be observed after repeated expansion work"
        );
    }

    #[test]
    fn include_directive_parser_accepts_xyce_aliases_exactly() {
        assert_eq!(
            parse_include_directive(".include \"model cards/mod.inc\"").as_deref(),
            Some("model cards/mod.inc")
        );
        assert_eq!(
            parse_include_directive(".INC incFile1").as_deref(),
            Some("incFile1")
        );
        assert_eq!(
            parse_include_directive(".incl 'sub1/include1'").as_deref(),
            Some("sub1/include1")
        );
        assert_eq!(parse_include_directive(".includex bad"), None);
        assert_eq!(parse_include_directive(".incbin bad"), None);
    }

    /// A one-argument `.lib` names a file when it carries a path or a model
    /// source extension (LTspice's `.lib UniversalOpAmp2.lib`); any other
    /// one-argument card opens a section.
    #[test]
    fn a_one_argument_lib_card_names_a_file_or_a_section() {
        for card in [
            ".lib UniversalOpAmp2.lib",
            ".LIB \"vendor models/opamps.sub\"",
            ".lib ../models/opamps",
            ".lib standard.mos",
            ".lib 45nm_HP.pm",
        ] {
            assert!(parse_include_directive(card).is_some(), "{card}");
            assert_eq!(parse_lib_directive(card), None, "{card}");
        }
        assert_eq!(
            parse_include_directive(".lib 'opamps.lib'").as_deref(),
            Some("opamps.lib")
        );
        assert_eq!(parse_include_directive(".lib TT"), None);
        assert_eq!(
            parse_lib_directive(".lib TT"),
            Some(("TT".to_owned(), None))
        );
        assert_eq!(
            parse_lib_directive(".lib models.lib TT"),
            Some(("models.lib".to_owned(), Some("TT".to_owned())))
        );
        assert_eq!(parse_include_directive(".lib models.lib TT"), None);
    }

    /// ngspice 46 includes `r9.inc` for `.include r9.inc;c` (a `;` ends the
    /// card outside quotes, as it does in Xyce); RSpice looked for a file
    /// named `r9.inc;c`. A quoted `;` is still part of the name.
    #[test]
    fn a_semicolon_ends_an_include_or_lib_card_outside_quotes() {
        assert_eq!(
            parse_include_directive(".include r9.inc;c").as_deref(),
            Some("r9.inc")
        );
        assert_eq!(
            parse_include_directive(".inc r9.inc ; trailing").as_deref(),
            Some("r9.inc")
        );
        assert_eq!(
            parse_include_directive(".include \"wave;file.inc\";c").as_deref(),
            Some("wave;file.inc")
        );
        assert_eq!(parse_include_directive(".include;r9.inc"), None);
        assert_eq!(
            parse_lib_directive(".lib tt;c"),
            Some(("tt".to_owned(), None))
        );
        assert_eq!(
            parse_include_directive(".lib models.lib;c").as_deref(),
            Some("models.lib")
        );
        assert_eq!(
            parse_lib_directive(".lib models.lib tt;c"),
            Some(("models.lib".to_owned(), Some("tt".to_owned())))
        );
    }

    #[test]
    fn include_processor_expands_xyce_include_aliases() {
        let dir = unique_include_temp_dir("aliases");
        std::fs::create_dir_all(&dir).expect("create include alias fixture");
        let deck_path = dir.join("deck.cir");
        std::fs::write(dir.join("incFile1"), "R1 1 2 1\n").expect("write incFile1");
        std::fs::write(dir.join("incFile2"), "R2 2 3 1\n").expect("write incFile2");
        std::fs::write(dir.join("incFile3"), "R3 3 0 1\n").expect("write incFile3");

        let deck = ".INC incFile1\n.INCL incFile2\n.INCLUDE incFile3\n";
        std::fs::write(&deck_path, deck).expect("write deck");
        let mut processor = IncludeProcessor::new(&deck_path);
        let expanded = processor
            .expand_content(deck, &deck_path)
            .expect("include aliases expand");

        assert!(expanded.contains("R1 1 2 1"), "{expanded}");
        assert!(expanded.contains("R2 2 3 1"), "{expanded}");
        assert!(expanded.contains("R3 3 0 1"), "{expanded}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A rewriting expansion offers each line with the file and line that
    /// wrote it, so a line of an included file is replaced where it stands
    /// and an identical line of the deck is not; the expansion is otherwise
    /// the plain one, and records the same dependencies.
    #[test]
    fn a_rewriting_expansion_replaces_a_line_by_the_file_that_wrote_it() {
        let dir = unique_include_temp_dir("rewriting");
        std::fs::create_dir_all(dir.join("models")).expect("create rewrite fixture");
        let deck_path = dir.join("deck.cir");
        let included = dir.join("models").join("amp.inc");
        std::fs::write(&included, "* amp\n.hdl \"amp.va\"\nX1 a b amp\n").expect("write include");
        let deck = "deck\n.hdl \"amp.va\"\n.include \"models/amp.inc\"\n.end\n";
        let mut processor = IncludeProcessor::new(&deck_path);
        let plain = processor
            .expand_content(deck, &deck_path)
            .expect("the deck expands");
        let canonical = included.canonicalize().expect("canonical include");
        let mut offered = Vec::new();
        let rewritten = processor
            .expand_content_rewriting(deck, &deck_path, &mut |origin, text| {
                offered.push((origin.path.clone(), origin.line, text.to_owned()));
                (origin
                    .path
                    .as_deref()
                    .and_then(|path| path.canonicalize().ok())
                    == Some(canonical.clone())
                    && origin.line == 2)
                    .then(|| ".veriloga \"sealed\" amp".to_owned())
            })
            .expect("the deck expands");
        assert_eq!(
            rewritten,
            plain.replacen(".hdl \"amp.va\"\nX1", ".veriloga \"sealed\" amp\nX1", 1),
            "{rewritten}"
        );
        assert!(
            rewritten.starts_with("deck\n.hdl \"amp.va\"\n"),
            "{rewritten}"
        );
        assert_eq!(offered.len(), plain.lines().count(), "{offered:?}");
        assert_eq!(processor.resolved_dependencies().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn executable_snapshots_refuse_to_promote_local_input_options() {
        let dir = unique_include_temp_dir("snapshot-grammar");
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.join("study.cir");
        let library = dir.join("parts.lib");
        let deck = "study\n.lib parts.lib tt\n.param p={log(100)}\n.end\n";
        for marker in [
            "rspice_dialect=xyce",
            "rspice_source=ltspice",
            "rspice_exp_repeat=ltspice",
            "rspice_statistics=nominal",
        ] {
            std::fs::write(
                &library,
                format!(".lib tt\n.options reltol=1e-3\n+ {marker}\nR1 a 0 1k\n.endl tt\n"),
            )
            .unwrap();
            let parsed = crate::netlist::Netlist::parse_with_path(deck, &root).unwrap();
            assert_eq!(parsed.params.get("p"), Some(100f64.ln()));
            let error = IncludeProcessor::new(&dir)
                .expand_content_rewriting(deck, &root, &mut |_, _| None)
                .unwrap_err();
            let ParseError::UnsupportedCapability {
                origin, capability, ..
            } = error
            else {
                panic!("expected unsupported scope for {marker}: {error}");
            };
            assert_eq!(capability, "netlist.scoped_input_expansion");
            assert!(origin.path.unwrap().ends_with("parts.lib"));
            assert_eq!(origin.line, 3);
        }
        // Empty or equivalent child settings and unread sections are safe.
        std::fs::write(&library,
            ".lib ff\n.options rspice_dialect=ltspice\n.endl ff\n.lib tt\n.options rspice_dialect=xyce\n.endl tt\n"
        ).unwrap();
        let same = deck.replace("study\n", "study\n.options rspice_dialect=xyce\n");
        let text = IncludeProcessor::new(&dir)
            .expand_content_rewriting(&same, &root, &mut |_, _| None)
            .unwrap();
        let parsed = crate::netlist::Netlist::parse(&text).unwrap();
        assert_eq!(parsed.params.get("p"), Some(2.0));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Spectre file has no title line, so its rewritten expansion, read
    /// again without its path, would take its first statement for one. The
    /// expansion writes the root's title first, and every line after it
    /// still reads back to the line that wrote it.
    #[test]
    fn a_rewritten_spectre_root_is_titled_so_its_first_statement_stays_a_statement() {
        let dir = unique_include_temp_dir("spectre-title");
        std::fs::create_dir_all(&dir).expect("create the Spectre fixture");
        let root = dir.join("divider.scs");
        let deck = "v1 (a 0) vsource dc=1\nr1 (a b) resistor r=1k\nr2 (b 0) resistor r=1k\n";
        std::fs::write(&root, deck).expect("write the Spectre root");
        let with_path = crate::netlist::Netlist::parse_with_path(deck, &root)
            .expect("the root parses with its path");
        let (text, lines) = IncludeProcessor::new(&root)
            .expand_content_rewriting_with_line_map_and_abort(
                deck,
                &root,
                &mut |_, _| None,
                &NoAbort,
            )
            .expect("the root expands");
        assert_eq!(
            text.lines().next(),
            Some(with_path.title.as_str()),
            "{text}"
        );
        let without_path = crate::netlist::Netlist::parse(&text).expect("the text parses");
        assert_eq!(without_path.title, with_path.title);
        assert_eq!(
            without_path.elements.len(),
            3,
            "{:?}",
            without_path.elements
        );
        assert_eq!(lines.len(), text.lines().count());
        assert_eq!(
            lines.locate(1),
            Some(NetlistSourceLocation::in_file(&root, 0))
        );
        assert_eq!(
            lines.locate(2),
            Some(NetlistSourceLocation::in_file(&root, 1))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dependency_trace_is_replaced_for_each_top_level_expansion() {
        let dir = unique_include_temp_dir("dependency-trace-reuse");
        std::fs::create_dir_all(&dir).expect("create trace fixture");
        let deck_path = dir.join("deck.cir");
        std::fs::write(dir.join("a.inc"), "Ra 1 0 1k\n").expect("write a");
        std::fs::write(dir.join("b.inc"), "Rb 2 0 2k\n").expect("write b");
        let mut processor = IncludeProcessor::new(&deck_path);

        processor
            .expand_content(".include a.inc\n", &deck_path)
            .expect("first expansion");
        assert_eq!(processor.resolved_dependencies().len(), 1);
        assert_eq!(
            processor.resolved_dependencies()[0].requested_path(),
            "a.inc"
        );

        processor
            .expand_content(".include b.inc\n", &deck_path)
            .expect("second expansion");
        assert_eq!(processor.resolved_dependencies().len(), 1);
        assert_eq!(
            processor.resolved_dependencies()[0].requested_path(),
            "b.inc"
        );

        std::fs::remove_dir_all(dir).expect("remove trace fixture");
    }

    #[test]
    fn mapped_include_expansion_preserves_nested_source_boundaries_and_lines() {
        let dir = unique_include_temp_dir("mapped-origins");
        let nested = dir.join("nested");
        std::fs::create_dir_all(&nested).expect("create mapped include fixture");
        let deck_path = dir.join("deck.cir");
        let child_path = nested.join("child.inc");
        let leaf_path = nested.join("leaf.inc");
        std::fs::write(
            &child_path,
            "Rchild 1 0 1\n.include leaf.inc\n.end\nRignored 9 0 9\n",
        )
        .expect("write child include");
        std::fs::write(&leaf_path, "Rleaf 2 0 2\n").expect("write leaf include");
        let deck = "mapped title\n.include nested/child.inc\nRtop 3 0 3\n.end\n";

        // ngspice comments an included `.end` out and reads on.
        let mapped = IncludeProcessor::new(&deck_path)
            .expand_content_mapped_with_abort(deck, &deck_path, &NoAbort)
            .expect("mapped expansion succeeds");
        assert_eq!(
            mapped.render(),
            "mapped title\nRchild 1 0 1\nRleaf 2 0 2\n*.end\nRignored 9 0 9\nRtop 3 0 3\n.end\n"
        );

        // Xyce stops reading the included source at its `.END`.
        let mut processor =
            IncludeProcessor::new(&deck_path).with_expression_dialect(ExpressionDialect::Xyce);
        let mapped = processor
            .expand_content_mapped_with_abort(deck, &deck_path, &NoAbort)
            .expect("mapped expansion succeeds");
        assert_eq!(
            mapped.render(),
            "mapped title\nRchild 1 0 1\nRleaf 2 0 2\nRtop 3 0 3\n.end\n"
        );

        let child_canonical = child_path.canonicalize().expect("canonical child path");
        let leaf_canonical = leaf_path.canonicalize().expect("canonical leaf path");
        assert_eq!(
            mapped.items,
            vec![
                ExpandedSourceItem::EnterSource {
                    declaration: None,
                    path: deck_path.clone(),
                },
                ExpandedSourceItem::Line {
                    text: "mapped title".to_string(),
                    origin: NetlistSourceLocation::in_file(&deck_path, 1),
                },
                ExpandedSourceItem::EnterSource {
                    declaration: None,
                    path: child_canonical.clone(),
                },
                ExpandedSourceItem::Line {
                    text: "Rchild 1 0 1".to_string(),
                    origin: NetlistSourceLocation::in_file(&child_canonical, 1),
                },
                ExpandedSourceItem::EnterSource {
                    declaration: None,
                    path: leaf_canonical.clone(),
                },
                ExpandedSourceItem::Line {
                    text: "Rleaf 2 0 2".to_string(),
                    origin: NetlistSourceLocation::in_file(&leaf_canonical, 1),
                },
                ExpandedSourceItem::ExitSource {
                    path: leaf_canonical,
                    eof_line: 2,
                },
                ExpandedSourceItem::EndCard {
                    origin: NetlistSourceLocation::in_file(&child_canonical, 3),
                },
                ExpandedSourceItem::ExitSource {
                    path: child_canonical,
                    eof_line: 5,
                },
                ExpandedSourceItem::Line {
                    text: "Rtop 3 0 3".to_string(),
                    origin: NetlistSourceLocation::in_file(&deck_path, 3),
                },
                ExpandedSourceItem::Line {
                    text: ".end".to_string(),
                    origin: NetlistSourceLocation::in_file(&deck_path, 4),
                },
                ExpandedSourceItem::ExitSource {
                    path: deck_path.clone(),
                    eof_line: 5,
                },
            ]
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn include_processor_uses_xyce_top_level_fallback_after_local_path() {
        let dir = unique_include_temp_dir("fallback");
        let sub1 = dir.join("sub1");
        let sub2 = sub1.join("sub2");
        std::fs::create_dir_all(&sub2).expect("create nested include fixture");
        let deck_path = dir.join("deck.cir");
        std::fs::write(
            sub1.join("include1"),
            ".INC sub2/local\n.INC sub1/sub2/top\n.INC precedence/wins_local\n",
        )
        .expect("write include1");
        std::fs::write(sub2.join("local"), "RLOCAL 1 0 3\n").expect("write local include");
        std::fs::write(sub2.join("top"), "RTOP 1 0 4\n").expect("write fallback include");
        std::fs::create_dir_all(sub1.join("precedence")).expect("create local precedence dir");
        std::fs::create_dir_all(dir.join("precedence")).expect("create top precedence dir");
        std::fs::write(sub1.join("precedence").join("wins_local"), "RWIN 1 0 5\n")
            .expect("write local precedence include");
        std::fs::write(dir.join("precedence").join("wins_local"), "RLOSE 1 0 6\n")
            .expect("write top precedence include");

        let deck = ".INC sub1/include1\n";
        std::fs::write(&deck_path, deck).expect("write deck");
        let mut processor = IncludeProcessor::new(&deck_path);
        let expanded = processor
            .expand_content(deck, &deck_path)
            .expect("nested include fallback expands");

        assert!(expanded.contains("RLOCAL 1 0 3"), "{expanded}");
        assert!(expanded.contains("RTOP 1 0 4"), "{expanded}");
        assert!(expanded.contains("RWIN 1 0 5"), "{expanded}");
        assert!(!expanded.contains("RLOSE"), "{expanded}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn include_processor_uses_xyce_execution_dir_fallback_after_top_level_path() {
        let exec_dir = unique_include_temp_dir("execution-fallback");
        let top_dir = exec_dir.join("top");
        let include_dir = top_dir.join("sub1");
        std::fs::create_dir_all(&include_dir).expect("create nested include fixture");
        let deck_path = top_dir.join("deck.cir");
        std::fs::write(
            include_dir.join("include1"),
            ".INC local\n.INC top\n.INC execution\n.INC precedence/wins_top\n",
        )
        .expect("write include1");
        std::fs::write(include_dir.join("local"), "RLOCAL 1 0 3\n").expect("write local include");
        std::fs::write(top_dir.join("top"), "RTOP 1 0 4\n").expect("write top include");
        std::fs::write(exec_dir.join("execution"), "REXEC 1 0 5\n")
            .expect("write execution include");
        std::fs::create_dir_all(top_dir.join("precedence")).expect("create top precedence dir");
        std::fs::create_dir_all(exec_dir.join("precedence"))
            .expect("create execution precedence dir");
        std::fs::write(top_dir.join("precedence").join("wins_top"), "RWIN 1 0 6\n")
            .expect("write top precedence include");
        std::fs::write(
            exec_dir.join("precedence").join("wins_top"),
            "RLOSE 1 0 7\n",
        )
        .expect("write execution precedence include");

        let deck = ".INC sub1/include1\n";
        std::fs::write(&deck_path, deck).expect("write deck");
        let mut processor = IncludeProcessor::new_with_execution_dir(&deck_path, Some(&exec_dir));
        let expanded = processor
            .expand_content(deck, &deck_path)
            .expect("execution fallback expands");

        assert!(expanded.contains("RLOCAL 1 0 3"), "{expanded}");
        assert!(expanded.contains("RTOP 1 0 4"), "{expanded}");
        assert!(expanded.contains("REXEC 1 0 5"), "{expanded}");
        assert!(expanded.contains("RWIN 1 0 6"), "{expanded}");
        assert!(!expanded.contains("RLOSE"), "{expanded}");
        let _ = std::fs::remove_dir_all(exec_dir);
    }

    /// ngspice skips the quotes around a `.lib` section name, so `'tt'`
    /// selects section `tt` (expand_section_ref in inpcom.c). The quotes used
    /// to stay in the name, and the failure printed the library with its
    /// Windows verbatim `\\?\` prefix.
    #[test]
    fn quoted_library_section_names_select_the_section() {
        let dir = unique_include_temp_dir("quoted-section");
        std::fs::create_dir_all(&dir).expect("create quoted section fixture");
        let deck_path = dir.join("deck.cir");
        std::fs::write(
            dir.join("models.lib"),
            ".lib TT\nRTT 1 0 2k\n.endl 'TT'\n.lib FF\nRFF 1 0 500\n.endl FF\n",
        )
        .expect("write sectioned library");

        for card in [
            ".lib models.lib 'tt'",
            ".lib models.lib \"tt\"",
            ".lib 'models.lib' 'tt'",
        ] {
            let mut processor = IncludeProcessor::new(&deck_path);
            let expanded = processor
                .expand_content(&format!("quoted section\n{card}\n.end\n"), &deck_path)
                .unwrap_or_else(|error| panic!("{card}: {error}"));
            assert!(expanded.contains("RTT 1 0 2k"), "{card}: {expanded}");
            assert!(!expanded.contains("RFF"), "{card}: {expanded}");
        }

        let error = IncludeProcessor::new(&deck_path)
            .expand_content("missing section\n.lib models.lib 'ss'\n.end\n", &deck_path)
            .expect_err("section ss is absent");
        let message = error.to_string();
        assert!(
            message.contains("library section 'ss' was not found"),
            "{message}"
        );
        assert!(!message.contains(r"\\?\"), "{message}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn include_processor_resolves_xyce_drive_relative_paths_from_top_level() {
        let dir = unique_include_temp_dir("drive-relative");
        let sub1 = dir.join("sub1");
        std::fs::create_dir_all(&sub1).expect("create drive-relative fixture");
        let deck_path = dir.join("deck.cir");
        std::fs::write(sub1.join("include1"), ".INC C:drive_file\n")
            .expect("write drive-relative include");
        std::fs::write(dir.join("drive_file"), "RDRIVE 1 0 7\n").expect("write drive file");

        let deck = ".INC sub1\\include1\n";
        std::fs::write(&deck_path, deck).expect("write deck");
        let mut processor = IncludeProcessor::new(&deck_path);
        let expanded = processor
            .expand_content(deck, &deck_path)
            .expect("drive-relative include expands");

        assert!(expanded.contains("RDRIVE 1 0 7"), "{expanded}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn inline_library_definitions_are_omitted_with_nested_scope_tracking() {
        let deck = "\
.lib Unused
.invalid line hidden from the parser
.include missing-file.inc
.lib missing-library.lib nominal
.lib nested
Rhidden 1 0 1
.endl NESTED
.endl unused
Rkept 1 0 2
";
        let deck_path = Path::new("deck.cir");
        let expanded = IncludeProcessor::new(deck_path)
            .expand_content(deck, deck_path)
            .expect("inline library definitions preprocess");

        assert_eq!(expanded, "Rkept 1 0 2\n");
    }

    /// A deck parsed from memory leaves out the inline sections the same deck
    /// parsed from its path leaves out, nested ones included, records them as
    /// unread, and keeps the number of every line after them.
    #[test]
    fn an_in_memory_root_leaves_out_the_inline_sections_a_path_backed_root_does() {
        let deck = "title\n.lib Unused\nRhidden 1 0 1\n.lib nested\nRdeeper 1 0 1\n.endl NESTED\n.endl unused\nRkept 1 0 2\n.end\n";

        let (read, unread) = read_library_sections(deck, &[]).expect("sections balance");

        assert_eq!(read, "title\n\n\n\n\n\n\nRkept 1 0 2\n.end\n");
        assert_eq!(
            unread,
            vec![UnreadSourceRegion {
                source: None,
                lines: 3..=6,
                reason: UnreadSourceReason::LibrarySection {
                    name: "Unused".to_owned()
                },
            }]
        );
        let element_names = |netlist: crate::netlist::Netlist| {
            netlist
                .elements
                .into_iter()
                .map(|element| element.name)
                .collect::<Vec<_>>()
        };
        let from_memory = crate::netlist::Netlist::parse(deck).expect("in-memory deck parses");
        assert_eq!(from_memory.unread_root_source().count(), 1);
        let from_path =
            crate::netlist::Netlist::parse_with_path(deck, Path::new("memory-parity.cir"))
                .expect("path-backed deck parses");
        assert_eq!(element_names(from_memory), element_names(from_path));
        assert!(
            read_library_sections("title\n.lib open\nR1 1 0 1\n", &[]).is_err(),
            "an unclosed section fails from memory as it does from a path"
        );
    }

    /// A library read for the sections its `.lib` lines select keeps their
    /// lines and those outside every section, ignoring the case of a
    /// section's name, and leaves out the other sections and the cards
    /// around every section, each line keeping its number.
    #[test]
    fn a_library_is_read_for_the_sections_its_lines_select() {
        let library = "* corners\n.param shared=1\n.LIB TT\n.param corner=0\n.lib 'x.l' MOS\n.ENDL TT\n.lib ff\n.param corner=1\n.endl ff\n.lib mos\n.model n nmos\n.endl mos\n";

        let (read, _) = read_library_sections(library, &["tt", "MOS"]).expect("sections balance");

        assert_eq!(
            read,
            "* corners\n.param shared=1\n\n.param corner=0\n.lib 'x.l' MOS\n\n\n\n\n\n.model n nmos\n\n"
        );
        let (read, _) = read_library_sections(library, &[]).expect("sections balance");
        assert_eq!(read, "* corners\n.param shared=1\n\n\n\n\n\n\n\n\n\n\n");
    }

    #[test]
    fn external_library_section_still_expands_after_inline_definition() {
        let dir = unique_include_temp_dir("inline-and-external-lib");
        std::fs::create_dir_all(&dir).expect("create library fixture");
        let deck_path = dir.join("deck.cir");
        std::fs::write(
            dir.join("models.lib"),
            ".lib nominal\n.param selected=7\n.include child.lib\n.endl NOMINAL\n",
        )
        .expect("write library fixture");
        std::fs::write(
            dir.join("child.lib"),
            ".lib low\n.param inherited=1\n.endl low\n.lib nominal\n.param inherited=9\n.endl nominal\n",
        )
        .expect("write nested library fixture");
        let deck = "\
.lib ignored
.invalid hidden
.endl ignored
.lib models.lib nominal
R1 1 0 {selected}
";
        let expanded = IncludeProcessor::new(&deck_path)
            .expand_content(deck, &deck_path)
            .expect("external library section expands");

        assert!(expanded.contains(".param selected=7"), "{expanded}");
        assert!(expanded.contains(".param inherited=9"), "{expanded}");
        assert!(!expanded.contains(".param inherited=1"), "{expanded}");
        assert!(expanded.contains("R1 1 0 {selected}"), "{expanded}");
        assert!(!expanded.contains("hidden"), "{expanded}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A mislabelled `.ENDL` closes its section instead of failing the parse.
    ///
    /// Foundry PDKs ship this typo — GF180MCU's `sm141064.ngspice` opens
    /// `.LIB dio` and closes it with `.endl diode` — and every reference
    /// simulator loads them, because the label is documentation rather than
    /// structure. Rejecting the deck would make RSpice the only simulator
    /// that cannot read a released Apache-2.0 PDK. The following sections
    /// must still resolve, which is what proves the frame closed at the
    /// right place rather than being skipped.
    #[test]
    fn mislabelled_endl_closes_its_section_and_later_sections_still_resolve() {
        let dir = unique_include_temp_dir("mislabelled-endl");
        std::fs::create_dir_all(&dir).expect("create mislabelled .endl fixture");
        let library_path = dir.join("corners.lib");
        std::fs::write(
            &library_path,
            ".lib dio\n.param junction=1\n.endl diode\n.lib res\n.param sheet=2\n.endl res\n",
        )
        .expect("write mislabelled .endl fixture");
        let deck_path = dir.join("deck.cir");

        for (section, expected, rejected) in [
            ("dio", "junction=1", "sheet=2"),
            ("res", "sheet=2", "junction=1"),
        ] {
            let expanded = IncludeProcessor::new(&deck_path)
                .expand_content(
                    &format!(".lib 'corners.lib' {section}\nR1 1 0 1\n"),
                    &deck_path,
                )
                .expect("mislabelled .endl must not reject the library");
            assert!(expanded.contains(expected), "{section}: {expanded}");
            assert!(!expanded.contains(rejected), "{section}: {expanded}");
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn inactive_library_end_card_does_not_preempt_selected_section() {
        let dir = unique_include_temp_dir("inactive-lib-end-card");
        std::fs::create_dir_all(&dir).expect("create inactive library END fixture");
        let library_path = dir.join("corners.lib");
        std::fs::write(
            &library_path,
            ".lib SS\n.param corner=1\n.end\n.endl SS\n.lib TT\n.param corner=2\n.endl TT\n",
        )
        .expect("write inactive library END fixture");

        let expanded = IncludeProcessor::new(&dir)
            .process_lib("corners.lib", Some("TT"))
            .expect("inactive SS .END must not prevent TT selection");

        assert!(expanded.contains(".param corner=2"), "{expanded}");
        assert!(!expanded.contains(".param corner=1"), "{expanded}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn inline_library_scope_errors_are_line_aware() {
        for (deck, expected_line, expected_message) in [
            (
                ".endl orphan\n",
                1,
                ".ENDL encountered without an open .LIB section",
            ),
            (
                ".lib unfinished\nR1 1 0 1\n",
                1,
                "Library section 'unfinished' missing .ENDL",
            ),
        ] {
            let err = IncludeProcessor::new(Path::new("deck.cir"))
                .expand_content(deck, Path::new("deck.cir"))
                .expect_err("malformed inline library scope must reject");
            match err {
                ParseError::Syntax { line, message } => {
                    assert_eq!(line, expected_line, "{message}");
                    assert!(message.contains(expected_message), "{message}");
                }
                other => panic!("expected syntax error, got {other:?}"),
            }
        }
    }

    #[test]
    fn lib_parser_rejects_longer_directive_lookalikes() {
        assert_eq!(parse_lib_directive(".libs foo"), None);
        assert_eq!(parse_lib_directive(".library foo"), None);
        assert_eq!(
            parse_lib_directive(".LIB \"model cards.lib\" nominal"),
            Some(("model cards.lib".to_string(), Some("nominal".to_string())))
        );
    }

    fn sealed_test_path(name: &str) -> PathBuf {
        #[cfg(windows)]
        {
            PathBuf::from(r"C:\rspice-sealed-tests").join(name)
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("/rspice-sealed-tests").join(name)
        }
    }

    fn sealed_bundle(
        sources: Vec<(PathBuf, String)>,
        edges: Vec<SealedSourceEdge>,
    ) -> SealedSourceBundle {
        SealedSourceBundle::try_new_with_edges(sources, edges)
            .expect("sealed fixture is internally consistent")
    }

    #[test]
    fn sealed_model_source_adapts_the_spectre_spice_boundary_line() {
        let root = sealed_test_path("interop.scs");
        let bundle = sealed_bundle(
            vec![(
                root.clone(),
                "simulator lang=spice\n.model nch NMOS (LEVEL=1)\n".to_owned(),
            )],
            Vec::new(),
        );
        let expanded = IncludeProcessor::new_sealed(&root, bundle)
            .process_sealed_root(&root, None)
            .expect("qualified Spectre SPICE source materializes");
        assert!(
            expanded.contains("* RSpice spectre-spice/1 presentation directive"),
            "{expanded}"
        );
        assert!(!expanded.lines().any(|line| line == "simulator lang=spice"));
        assert!(expanded.contains(".model nch"), "{expanded}");
    }

    /// Expand a sealed Spectre deck whose `include` reads `child`.
    fn expand_spectre_with_child(
        top: &str,
        child_name: &str,
        child: &str,
    ) -> Result<String, ParseError> {
        let root = sealed_test_path("top.scs");
        let child_path = sealed_test_path(child_name);
        let bundle = sealed_bundle(
            vec![
                (root.clone(), top.to_owned()),
                (child_path.clone(), child.to_owned()),
            ],
            vec![SealedSourceEdge {
                owner: root.clone(),
                requested_path: child_name.to_owned(),
                target: child_path,
            }],
        );
        IncludeProcessor::new_sealed(&root, bundle).process_sealed_root(&root, None)
    }

    #[test]
    fn an_included_spectre_source_shares_the_deck_top_level_names() {
        let error = expand_spectre_with_child(
            "simulator lang=spectre\nv1 (a 0) vsource dc=1\ninclude \"child.scs\"\n",
            "child.scs",
            "simulator lang=spectre\nr1 (A 0) resistor r=1k\n",
        )
        .expect_err("a node spelled in two cases across files is refused");
        let message = error.to_string();
        assert!(
            message.contains("Spectre node names 'a' (")
                && message.contains("top.scs:2) and 'A' (")
                && message.contains("child.scs:2) differ only in case across the deck's files"),
            "{message}"
        );

        expand_spectre_with_child(
            "simulator lang=spectre\nv1 (a 0) vsource dc=1\ninclude \"child.scs\"\n",
            "child.scs",
            "simulator lang=spectre\nr1 (a 0) resistor r=1k\n",
        )
        .expect("one spelling across files is accepted");
    }

    #[test]
    fn only_the_selected_library_section_meets_the_deck() {
        let library = "simulator lang=spectre\nlibrary corners\nsection tt\nparameters vth=0.4\nendsection tt\nsection ff\nparameters VTH=0.3\nendsection ff\nendlibrary\n";
        expand_spectre_with_child(
            "simulator lang=spectre\ninclude \"corners.scs\" section=tt\nparameters w=vth*2\n",
            "corners.scs",
            library,
        )
        .expect("the unselected section's spelling never meets the deck");
        let error = expand_spectre_with_child(
            "simulator lang=spectre\ninclude \"corners.scs\" section=ff\nparameters w=vth*2\n",
            "corners.scs",
            library,
        )
        .expect_err("the selected section's spelling meets the deck's");
        let message = error.to_string();
        assert!(
            message.contains("Spectre parameter names 'vth' (")
                && message.contains("top.scs:3) and 'VTH' (")
                && message.contains("corners.scs:7)"),
            "{message}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn sealed_bundle_accepts_restored_windows_source_identities_off_host() {
        let root = PathBuf::from(r"C:\projects\rspice\models\root.lib");
        let child = PathBuf::from(r"C:\projects\rspice\models\child.inc");
        let bundle = sealed_bundle(
            vec![
                (root.clone(), ".include child.inc\n".to_owned()),
                (child.clone(), ".model DPORT D\n".to_owned()),
            ],
            vec![SealedSourceEdge {
                owner: root.clone(),
                requested_path: "child.inc".to_owned(),
                target: child,
            }],
        );

        let expanded = IncludeProcessor::new_sealed(&root, bundle)
            .process_sealed_root(&root, None)
            .expect("foreign desktop identity resolves entirely in memory");

        assert!(expanded.contains("DPORT"), "{expanded}");
    }

    #[cfg(windows)]
    #[test]
    fn sealed_bundle_accepts_browser_posix_source_identities_off_host() {
        let root = PathBuf::from("/rspice-browser/model-sources/root.lib");
        let bundle = sealed_bundle(
            vec![(
                root.clone(),
                ".lib TT\n.model NPORT NMOS (LEVEL=1)\n.endl TT\n".to_owned(),
            )],
            Vec::new(),
        );

        let expanded = IncludeProcessor::new_sealed(&root, bundle)
            .process_sealed_root(&root, Some("TT"))
            .expect("browser virtual identity resolves entirely in memory");

        assert!(expanded.contains("NPORT"), "{expanded}");
    }

    #[test]
    fn sealed_materialization_uses_authenticated_edges_for_aliases_and_nested_sections() {
        let root = sealed_test_path("root.lib");
        let aliased = sealed_test_path("vendor/device.inc");
        let absolute = sealed_test_path("absolute.inc");
        let child = sealed_test_path("actual/child.lib");
        let absolute_literal = absolute.to_string_lossy().into_owned();
        let root_content = format!(
            ".lib TT\n.include \"alias path/device.inc\"\n.inc '{absolute_literal}'\n.lib 'search-name/child.lib' FAST\n.endl TT\n.lib SS\n.include missing-but-inactive.inc\n.endl SS\n"
        );
        let bundle = sealed_bundle(
            vec![
                (root.clone(), root_content),
                (
                    aliased.clone(),
                    ".model alias_n NMOS (LEVEL=1 KP=1e-3)\n".to_owned(),
                ),
                (
                    absolute.clone(),
                    ".model absolute_n NMOS (LEVEL=1 KP=2e-3)\n".to_owned(),
                ),
                (
                    child.clone(),
                    ".lib SLOW\n.model slow_n NMOS (LEVEL=1 KP=3e-3)\n.endl SLOW\n.lib FAST\n.model fast_n NMOS (LEVEL=1 KP=4e-3)\n.endl FAST\n"
                        .to_owned(),
                ),
            ],
            vec![
                SealedSourceEdge {
                    owner: root.clone(),
                    requested_path: "alias path/device.inc".to_owned(),
                    target: aliased,
                },
                SealedSourceEdge {
                    owner: root.clone(),
                    requested_path: absolute_literal,
                    target: absolute,
                },
                SealedSourceEdge {
                    owner: root.clone(),
                    requested_path: "search-name/child.lib".to_owned(),
                    target: child,
                },
            ],
        );

        let expanded = IncludeProcessor::new_sealed(&root, bundle)
            .process_sealed_root(&root, Some("tt"))
            .expect("selected section materializes only from authenticated edges");

        assert!(expanded.contains("alias_n"), "{expanded}");
        assert!(expanded.contains("absolute_n"), "{expanded}");
        assert!(expanded.contains("fast_n"), "{expanded}");
        assert!(!expanded.contains("slow_n"), "{expanded}");
        assert!(!expanded.contains("missing-but-inactive"), "{expanded}");
        assert!(expanded.lines().all(|line| {
            parse_include_directive(line).is_none() && parse_lib_directive(line).is_none()
        }));
    }

    /// A deck kept as text reads the files kept beside it by their paths
    /// from the file that names them, a section of a library too; an
    /// absolute path, or a file it does not keep, is the error on the line
    /// that names it.
    #[test]
    fn a_relative_bundle_reads_its_members_from_the_folder_of_the_file_naming_them() {
        let root = PathBuf::from("/amp.cir");
        let bundle = |deck: &str| {
            SealedSourceBundle::try_new_relative([
                (root.clone(), deck.to_owned()),
                (
                    PathBuf::from("/models/opamp.inc"),
                    ".include \"../common/r.inc\"\nRop a 0 1k\n".to_owned(),
                ),
                (
                    PathBuf::from("/common/r.inc"),
                    "Rcommon a 0 2k\n".to_owned(),
                ),
                (
                    PathBuf::from("/models/corners.lib"),
                    ".lib tt\nRtt a 0 3k\n.endl tt\n.lib ff\nRff a 0 4k\n.endl ff\n".to_owned(),
                ),
            ])
            .expect("the deck and its files")
        };
        let deck = "* amp\n.include models\\opamp.inc\n.lib \"../models/corners.lib\" ff\n";

        let expanded = IncludeProcessor::new_sealed(&root, bundle(deck))
            .expand_content_with_abort(deck, &root, &NoAbort)
            .expect("the deck's files are read from its folder");

        for read in ["Rop", "Rcommon", "Rff"] {
            assert!(expanded.contains(read), "{read} missing:\n{expanded}");
        }
        assert!(!expanded.contains("Rtt"), "{expanded}");

        for (line, requested, outside) in [
            (".include \"C:/pdk/models.lib\"", "C:/pdk/models.lib", true),
            (".include /pdk/models.lib", "/pdk/models.lib", true),
            (".include models/absent.inc", "models/absent.inc", false),
        ] {
            let deck = format!("* amp\nR1 a 0 1k\n{line}\n");
            let error = IncludeProcessor::new_sealed(&root, bundle(&deck))
                .expand_content_with_abort(&deck, &root, &NoAbort)
                .expect_err("the line names no file of the deck");
            let message = error.to_string();
            let place = if outside { "outside" } else { "not in" };
            assert!(
                message.ends_with(&format!(
                    "amp.cir:3: {requested} is {place} this deck. Add the file to the deck to use it."
                )),
                "{message}"
            );
            let ParseWithAbortError::Parse(ParseError::SourceNotInDeck {
                origin: Some(origin),
                requested: named,
                outside: said,
            }) = error
            else {
                panic!("not a file missing from the deck: {message}");
            };
            assert_eq!((origin.line, named.as_str(), said), (3, requested, outside));
        }

        // A file the deck keeps that names one it does not is the error on
        // that file's line.
        let nested = SealedSourceBundle::try_new_relative([
            (root.clone(), "* amp\n.include models/a.inc\n".to_owned()),
            (
                PathBuf::from("/models/a.inc"),
                "R1 a 0 1k\n.include ../absent.inc\n".to_owned(),
            ),
        ])
        .expect("the deck and its file");
        let error = IncludeProcessor::new_sealed(&root, nested)
            .expand_content_with_abort("* amp\n.include models/a.inc\n", &root, &NoAbort)
            .expect_err("the file names no file of the deck");
        let message = error.to_string();
        assert!(
            message.ends_with(
                "a.inc:2: ../absent.inc is not in this deck. Add the file to the deck to use it."
            ),
            "{message}"
        );
    }

    #[test]
    fn sealed_materialization_rejects_unlisted_edges_even_when_source_is_listed() {
        let root = sealed_test_path("unlisted-root.lib");
        let tempting = sealed_test_path("tempting.inc");
        let bundle = sealed_bundle(
            vec![
                (root.clone(), ".include tempting.inc\n".to_owned()),
                (tempting, "Rtempt 1 0 1k\n".to_owned()),
            ],
            Vec::new(),
        );

        let error = IncludeProcessor::new_sealed(&root, bundle)
            .process_sealed_root(&root, None)
            .expect_err("a listed source without an authenticated edge must not resolve");
        let message = error.to_string();
        assert!(
            message.contains("which is not among the files read with it"),
            "{message}"
        );
        assert!(message.contains("unlisted-root.lib:1"), "{message}");
    }

    #[test]
    fn sealed_materialization_rejects_missing_sections_cycles_and_spef_escape() {
        let section_root = sealed_test_path("section-root.lib");
        let section_bundle = sealed_bundle(
            vec![(
                section_root.clone(),
                ".lib TT\n.model only_tt D\n.endl TT\n".to_owned(),
            )],
            Vec::new(),
        );
        let missing = IncludeProcessor::new_sealed(&section_root, section_bundle)
            .process_sealed_root(&section_root, Some("FF"))
            .expect_err("missing external section must fail");
        assert!(missing.to_string().contains("section 'FF' was not found"));

        let cycle_root = sealed_test_path("cycle-root.lib");
        let cycle_child = sealed_test_path("cycle-child.inc");
        let cycle_bundle = sealed_bundle(
            vec![
                (cycle_root.clone(), ".include cycle-child.inc\n".to_owned()),
                (cycle_child.clone(), ".include cycle-root.lib\n".to_owned()),
            ],
            vec![
                SealedSourceEdge {
                    owner: cycle_root.clone(),
                    requested_path: "cycle-child.inc".to_owned(),
                    target: cycle_child.clone(),
                },
                SealedSourceEdge {
                    owner: cycle_child,
                    requested_path: "cycle-root.lib".to_owned(),
                    target: cycle_root.clone(),
                },
            ],
        );
        let cycle = IncludeProcessor::new_sealed(&cycle_root, cycle_bundle)
            .process_sealed_root(&cycle_root, None)
            .expect_err("sealed include cycle must fail");
        assert!(cycle.to_string().contains("Circular include/lib"));

        let spef_root = sealed_test_path("spef-root.lib");
        let spef = sealed_test_path("parasitics.spef");
        let spef_bundle = sealed_bundle(
            vec![
                (spef_root.clone(), ".include parasitics.spef\n".to_owned()),
                (spef.clone(), "*SPEF \"IEEE 1481-1998\"\n".to_owned()),
            ],
            vec![SealedSourceEdge {
                owner: spef_root.clone(),
                requested_path: "parasitics.spef".to_owned(),
                target: spef,
            }],
        );
        let spef_error = IncludeProcessor::new_sealed(&spef_root, spef_bundle)
            .process_sealed_root(&spef_root, None)
            .expect_err("SPEF must not escape sealed source handling");
        assert!(
            spef_error
                .to_string()
                .contains("filesystem-backed parasitic reads are forbidden")
        );
    }

    fn sealed_depth_bundle(source_count: usize) -> (PathBuf, SealedSourceBundle) {
        let paths = (0..source_count)
            .map(|index| sealed_test_path(&format!("depth/{index}.inc")))
            .collect::<Vec<_>>();
        let sources = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let content = if index + 1 < paths.len() {
                    format!(".include {}.inc\n", index + 1)
                } else {
                    "Rlast 1 0 1k\n".to_owned()
                };
                (path.clone(), content)
            })
            .collect::<Vec<_>>();
        let edges = paths
            .windows(2)
            .enumerate()
            .map(|(index, pair)| SealedSourceEdge {
                owner: pair[0].clone(),
                requested_path: format!("{}.inc", index + 1),
                target: pair[1].clone(),
            })
            .collect::<Vec<_>>();
        let root = paths[0].clone();
        (root, sealed_bundle(sources, edges))
    }

    #[test]
    fn sealed_include_depth_accepts_64_frames_and_rejects_65() {
        let (accepted_root, accepted_bundle) =
            sealed_depth_bundle(crate::resource::DEFAULT_MAX_INCLUDE_DEPTH);
        let accepted = IncludeProcessor::new_sealed(&accepted_root, accepted_bundle)
            .process_sealed_root(&accepted_root, None)
            .expect("the production include-depth boundary is accepted");
        assert!(accepted.contains("Rlast"));

        let (rejected_root, rejected_bundle) =
            sealed_depth_bundle(crate::resource::DEFAULT_MAX_INCLUDE_DEPTH + 1);
        let rejected = IncludeProcessor::new_sealed(&rejected_root, rejected_bundle)
            .process_sealed_root(&rejected_root, None)
            .expect_err("one frame beyond the production boundary must fail");
        assert!(matches!(
            rejected,
            ParseError::ResourceLimit(ResourceLimitError {
                resource: ResourceKind::IncludeDepth,
                requested: 65,
                limit: crate::resource::DEFAULT_MAX_INCLUDE_DEPTH,
            })
        ));
    }

    fn unique_include_temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rspice-include-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos()
        ))
    }

    /// A deck directory, two search-path directories, and the processor that
    /// searches them in order.
    fn search_path_fixture(label: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let root = unique_include_temp_dir(label);
        let deck_dir = root.join("deck");
        let first = root.join("first");
        let second = root.join("second");
        for dir in [&deck_dir, &first, &second] {
            std::fs::create_dir_all(dir).expect("create search-path fixture directory");
        }
        let deck_path = deck_dir.join("top.cir");
        std::fs::write(&deck_path, "search path fixture\n.end\n").expect("write fixture deck");
        (root, deck_path, first, second)
    }

    #[test]
    fn resolution_reports_the_stage_that_won_and_the_chain_it_walked() {
        let (_root, deck_path, first, second) = search_path_fixture("trace-order");
        std::fs::write(second.join("models.lib"), "Rsecond 1 0 2\n").expect("write library");

        let mut processor = IncludeProcessor::new(&deck_path);
        processor.add_lib_path(first.clone());
        processor.add_lib_path(second.clone());

        let resolution = processor
            .resolve_include_from_with_abort(&deck_path, "models.lib", &NoAbort)
            .expect("the second search path resolves the include");

        assert_eq!(resolution.stage(), IncludeSearchStage::LibraryPath(1));
        assert_eq!(resolution.resolved(), second.join("models.lib"));
        let stages = resolution
            .tried()
            .iter()
            .map(IncludeSearchCandidate::stage)
            .collect::<Vec<_>>();
        assert_eq!(
            stages,
            vec![
                IncludeSearchStage::IncludingFile,
                IncludeSearchStage::LibraryPath(0),
                IncludeSearchStage::LibraryPath(1),
                IncludeSearchStage::Conventional("lib"),
                IncludeSearchStage::Conventional("models"),
                IncludeSearchStage::Conventional("../lib"),
                IncludeSearchStage::Conventional("../models"),
            ],
            "the deck directory is the including-file, top-level and execution \
             directory at once and is walked exactly once"
        );
        assert!(resolution.shadowed().next().is_none());
    }

    #[test]
    fn resolution_records_a_later_file_of_the_same_relative_name_as_shadowed() {
        let (_root, deck_path, first, second) = search_path_fixture("trace-shadow");
        std::fs::write(first.join("models.lib"), "Rfirst 1 0 1\n").expect("write first library");
        std::fs::write(second.join("models.lib"), "Rsecond 1 0 2\n").expect("write second library");

        let mut processor = IncludeProcessor::new(&deck_path);
        processor.add_lib_path(first.clone());
        processor.add_lib_path(second.clone());

        let resolution = processor
            .resolve_include_from_with_abort(&deck_path, "models.lib", &NoAbort)
            .expect("the first search path wins");

        assert_eq!(resolution.stage(), IncludeSearchStage::LibraryPath(0));
        let shadowed = resolution.shadowed().collect::<Vec<_>>();
        assert_eq!(shadowed.len(), 1);
        assert_eq!(shadowed[0].stage(), IncludeSearchStage::LibraryPath(1));
        assert_eq!(shadowed[0].path(), second.join("models.lib"));
    }

    #[test]
    fn expansion_retains_the_resolution_trace_for_every_dependency() {
        let (_root, deck_path, first, _second) = search_path_fixture("trace-dependency");
        std::fs::write(first.join("models.lib"), "Rfirst 1 0 1\n").expect("write first library");

        let mut processor = IncludeProcessor::new(&deck_path);
        processor.add_lib_path(first.clone());
        let expanded = processor
            .expand_content("trace fixture\n.include models.lib\n.end\n", &deck_path)
            .expect("the deck expands through the search path");

        assert!(expanded.contains("Rfirst 1 0 1"));
        let dependencies = processor.resolved_dependencies();
        assert_eq!(dependencies.len(), 1);
        assert_eq!(
            dependencies[0].resolution().stage(),
            IncludeSearchStage::LibraryPath(0)
        );
        assert_eq!(
            dependencies[0].resolution().resolved(),
            first.join("models.lib")
        );
    }

    /// A file nothing holds is named with each folder looked in once: the
    /// deck's folder and those in or beside it by their paths from the deck,
    /// and a folder elsewhere by its full path.
    #[test]
    fn a_missing_include_names_each_folder_it_looked_in_once() {
        let (_root, deck_path, first, second) = search_path_fixture("trace-failure");
        let elsewhere = unique_include_temp_dir("trace-failure-elsewhere");

        let mut processor = IncludeProcessor::new(&deck_path);
        processor.add_lib_path(first.clone());
        processor.add_lib_path(second.clone());
        processor.add_lib_path(elsewhere.clone());

        let error = processor
            .resolve_include_from_with_abort(&deck_path, "absent.lib", &NoAbort)
            .expect_err("no chain stage holds the file");
        let ParseWithAbortError::Parse(ParseError::SourceNotFound {
            requested,
            looked_in,
            ..
        }) = error
        else {
            panic!("a missing include is not found: {error:?}");
        };

        assert_eq!(requested, "absent.lib");
        assert_eq!(
            looked_in,
            [
                "the deck's folder".to_owned(),
                "../first/".to_owned(),
                "../second/".to_owned(),
                display_source_path(&lexically_normalize_path(&elsewhere)),
                "lib/".to_owned(),
                "models/".to_owned(),
                "../lib/".to_owned(),
                "../models/".to_owned(),
            ]
        );
    }

    /// A deck read before it is saved names a file not on disk yet. Its
    /// includes resolve from the folder that file is in, never from a folder
    /// of the file's own name.
    #[test]
    fn the_folder_of_a_deck_not_on_disk_is_searched_as_a_folder() {
        let root = unique_include_temp_dir("unsaved-deck");
        let deck_dir = root.join("deck");
        let parts = deck_dir.join("parts");
        std::fs::create_dir_all(&parts).expect("create the deck's folders");
        std::fs::write(deck_dir.join("corners.lib"), "Rcorner 1 0 1\n").expect("write library");
        let deck_path = deck_dir.join("deck.cir");

        let processor = IncludeProcessor::new(&deck_path);
        let resolution = processor
            .resolve_include_from_with_abort(&parts.join("part.inc"), "corners.lib", &NoAbort)
            .expect("the deck's folder holds the library");

        assert_eq!(resolution.stage(), IncludeSearchStage::TopLevel);
        assert_eq!(resolution.resolved(), deck_dir.join("corners.lib"));
    }

    /// A `.lib` nothing holds says so at its line, the file first and then
    /// the folders looked in, without the deck's own path among them.
    #[test]
    fn a_missing_library_says_at_its_line_where_it_looked() {
        let root = unique_include_temp_dir("missing-library");
        let deck_dir = root.join("deck");
        std::fs::create_dir_all(&deck_dir).expect("create the deck's folder");
        let deck_path = deck_dir.join("deck.cir");

        let error = IncludeProcessor::new(&deck_path)
            .expand_content("* bench\n.lib \"corners.lib\" tt\n.end\n", &deck_path)
            .expect_err("nothing holds the library");
        let ParseError::SourceNotFound { .. } = error else {
            panic!("the library is not found: {error:?}");
        };

        assert_eq!(
            error.source_location(),
            Some(NetlistSourceLocation::in_file(&deck_path, 2))
        );
        assert_eq!(
            error.to_string(),
            format!(
                "{}:2: corners.lib not found (looked in the deck's folder, lib/, models/, \
                 ../lib/, ../models/)",
                display_source_path(&deck_path)
            )
        );
    }

    /// Every file a deck names and nothing holds is named at once, each at
    /// its own line, and the deck is read on past each one.
    #[test]
    fn every_missing_file_is_named_at_its_own_line() {
        let root = unique_include_temp_dir("missing-files");
        let deck_dir = root.join("deck");
        std::fs::create_dir_all(&deck_dir).expect("create the deck's folder");
        std::fs::write(deck_dir.join("found.inc"), "Rfound 1 0 1\n").expect("write include");
        let deck_path = deck_dir.join("deck.cir");
        let deck = "* bench\nV1 1 0 1\n.include found.inc\n.op\n.lib \"corners.lib\" tt\n\
                    .include models/missing.inc\nR2 1 0 1\n.end\n";

        let mut processor = IncludeProcessor::new(&deck_path);
        let error = processor
            .expand_content(deck, &deck_path)
            .expect_err("nothing holds two of the files");
        let ParseError::MissingSources(missing) = &error else {
            panic!("both missing files are named: {error:?}");
        };

        let folders = "(looked in the deck's folder, lib/, models/, ../lib/, ../models/)";
        let named = missing
            .iter()
            .map(|missing| {
                let origin = missing.source_location().expect("each is located");
                (origin.line, missing.to_string())
            })
            .collect::<Vec<_>>();
        let shown = display_source_path(&deck_path);
        assert_eq!(
            named,
            [
                (5, format!("{shown}:5: corners.lib not found {folders}")),
                (
                    6,
                    format!("{shown}:6: models/missing.inc not found {folders}")
                ),
            ]
        );
        assert_eq!(error.source_location(), missing[0].source_location());
        assert_eq!(
            processor.resolved_dependencies().len(),
            1,
            "the file the deck does hold is still read"
        );
    }

    #[test]
    fn relative_include_beside_the_deck_still_resolves_without_search_paths() {
        let (_root, deck_path, _first, _second) = search_path_fixture("trace-unchanged");
        let deck_dir = deck_path.parent().expect("deck directory");
        std::fs::write(deck_dir.join("beside.inc"), "Rbeside 1 0 1\n").expect("write include");

        let mut processor = IncludeProcessor::new(&deck_path);
        let expanded = processor
            .expand_content("unchanged fixture\n.include beside.inc\n.end\n", &deck_path)
            .expect("the including-file directory still wins");

        assert_eq!(expanded, "unchanged fixture\nRbeside 1 0 1\n.end\n");
        assert_eq!(
            processor.resolved_dependencies()[0].resolution().stage(),
            IncludeSearchStage::IncludingFile
        );
    }

    /// A Verilog-A source directive is resolved by the same chain, and says so
    /// in its own words when nothing on the chain holds the file.
    #[test]
    fn a_verilog_a_source_walks_the_include_chain_and_names_what_it_tried() {
        let (_root, deck_path, first, _second) = search_path_fixture("va-chain");
        let deck_dir = deck_path.parent().expect("deck directory");
        std::fs::write(deck_dir.join("d.va"), "// beside the deck\n").expect("write the model");
        std::fs::write(first.join("d.va"), "// on the search path\n").expect("write the shadow");

        let mut processor = IncludeProcessor::new(&deck_path);
        processor.add_lib_path(first.clone());

        let resolution = processor
            .resolve_verilog_source_from_with_abort(&deck_path, "d.va", &NoAbort)
            .expect("the including file's directory wins");
        assert_eq!(resolution.stage(), IncludeSearchStage::IncludingFile);
        assert_eq!(resolution.resolved(), deck_dir.join("d.va"));

        let error = processor
            .resolve_verilog_source_from_with_abort(&deck_path, "absent.va", &NoAbort)
            .expect_err("no chain stage holds the file");
        let ParseWithAbortError::Parse(error @ ParseError::SourceNotFound { .. }) = error else {
            panic!("a missing Verilog-A source is not found: {error:?}");
        };
        assert_eq!(
            error.to_string(),
            "absent.va not found (looked in the deck's folder, ../first/, lib/, models/, \
             ../lib/, ../models/)"
        );
    }

    /// Reading a Verilog-A source walks the same chain, returns the bytes the
    /// winner holds, and records the edge beside the includes, so the caller
    /// that seals it can check the host later.
    #[test]
    fn a_read_verilog_a_source_is_recorded_as_a_dependency_of_its_deck() {
        let (_root, deck_path, first, _second) = search_path_fixture("va-read");
        std::fs::write(first.join("only.va"), "module only; endmodule\n").expect("write the model");

        let mut processor = IncludeProcessor::new(&deck_path);
        processor.add_lib_path(first.clone());
        let dependency = processor
            .read_verilog_source_with_abort(&deck_path, 3, "only.va", &NoAbort)
            .expect("the search path holds the file");

        assert_eq!(dependency.source(), "module only; endmodule\n");
        assert_eq!(dependency.directive_line(), 3);
        assert_eq!(dependency.requested_path(), "only.va");
        assert_eq!(
            dependency.resolution().stage(),
            IncludeSearchStage::LibraryPath(0)
        );
        assert_eq!(processor.resolved_dependencies(), [dependency]);
        assert!(
            processor
                .read_verilog_source_with_abort(&deck_path, 4, "absent.va", &NoAbort)
                .is_err()
        );
        assert_eq!(processor.resolved_dependencies().len(), 1);
    }
}
