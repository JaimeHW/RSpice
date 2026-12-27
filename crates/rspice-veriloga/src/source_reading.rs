//! An editor's reading of a Verilog-A source: what the compiler's own front
//! end reads in it, put back where the user wrote it.
//!
//! The source is preprocessed as a compile preprocesses it, under the same
//! definitions, so the reading sees the branch of each conditional a compile
//! takes, every file an include pulls in and what every macro expands to. Its
//! expansion is then lexed and parsed by the compiler's lexer and parser.
//! Every name the parser reads is traced back through the expansion to the
//! place a user wrote it: in the line itself, in the arguments of a macro use,
//! or (for a name a macro's body writes) at that use, with the places the
//! body writes it.
//!
//! A reading is read where a user types, so it reads past what a compile
//! refuses: an undefined macro is left out, an include that names nothing
//! reads as an empty file, a definition still being written is passed over,
//! and a line the parser cannot read is read as blank, so the rest of the
//! file keeps its names. What it read past is in [`SourceReading::stops`].
//!
//! A reading crosses the browser's worker boundary, so it is plain data.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ast::{AnalogBlock, AnalogStatement, Item, Module, VarType};
use crate::preprocessor::reading::{LinePiece, RecordedDocument, Recorder};
use crate::preprocessor::{SourceDocument, SourceProvider, SourceProviderLimits};
use crate::{
    Lexer, Parser, PipelineControl, PreprocessorError, SourceMap, Span, Token, TokenKind,
    VerilogACompiler, VirtualCompileLimits, VirtualSourceBundle,
};

/// A stretch of one file of a reading, in bytes of that file as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Place {
    /// The file, by index into [`SourceReading::files`].
    pub file: u32,
    pub start: u32,
    pub end: u32,
}

impl Place {
    pub fn range(self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

/// What a declaration declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SymbolKind {
    Module,
    Port,
    Net,
    Parameter,
    Variable,
    Genvar,
    Branch,
    Function,
    Argument,
    Block,
    Nature,
    Discipline,
    /// A nature's access function: the `V` of `access = V`.
    Access,
}

impl SymbolKind {
    /// The word the language declares it with.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Port => "port",
            Self::Net => "net",
            Self::Parameter => "parameter",
            Self::Variable => "variable",
            Self::Genvar => "genvar",
            Self::Branch => "branch",
            Self::Function => "function",
            Self::Argument => "argument",
            Self::Block => "block",
            Self::Nature => "nature",
            Self::Discipline => "discipline",
            Self::Access => "access function",
        }
    }
}

/// One declared name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    pub name: String,
    pub kind: SymbolKind,
    /// The scope it is declared in, by index into [`SourceReading::scopes`].
    pub scope: u32,
    /// Where its name is written: in the declaration, in the arguments of a
    /// macro use, or, when a macro's body writes it, at that use.
    pub place: Place,
    /// One-based line of `place`.
    pub line: u32,
    /// The macro use whose body writes the name, by index into
    /// [`SourceReading::macro_uses`].
    pub through: Option<u32>,
    /// What its declaration says about it, as the source writes it:
    /// `inout electrical`, `parameter real = 1e5 from (0:inf)`.
    pub detail: String,
    /// A parameter's `desc` and `units`: `Open-loop gain (V/V)`.
    pub description: Option<String>,
    /// The arguments of an analog function, in order.
    pub arguments: Vec<String>,
}

/// One name as the parser read it, and the declaration it refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameUse {
    pub name: String,
    /// Where it is written; for a name a macro's body writes, the macro use.
    pub place: Place,
    /// One-based line of `place`.
    pub line: u32,
    /// Where the parser read it, in the reading's expanded text.
    pub at: u32,
    pub declaration: Option<u32>,
    /// The macro use whose body writes it, by index into
    /// [`SourceReading::macro_uses`].
    pub through: Option<u32>,
    /// For a name a macro's body writes: every place the bodies of the
    /// macros that wrote it write the name.
    pub body: Vec<Place>,
}

impl NameUse {
    /// Whether the user wrote the name where it is read, rather than a
    /// macro's body.
    pub fn written(&self) -> bool {
        self.through.is_none()
    }
}

/// A scope: a unit, a module, a function, a named block or a generate block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    /// Its extent in the reading's expanded text, both ends included.
    pub start: u32,
    pub end: u32,
    /// A unit or a module: what a whole module can see.
    pub module_level: bool,
}

/// A `` `define `` a reading took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroDefinition {
    pub name: String,
    pub params: Vec<String>,
    pub body: String,
    /// Where its name is written in the `` `define ``.
    pub place: Place,
    /// One-based line of `place`.
    pub line: u32,
}

/// A macro written with its backtick, or named by a directive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroUse {
    pub name: String,
    /// The name, with its backtick where it has one.
    pub place: Place,
    /// One-based line of `place`.
    pub line: u32,
    /// The definition in force, by index into [`SourceReading::macros`];
    /// `None` for a name the source never defined, or one only the build
    /// settings or the language define.
    pub definition: Option<u32>,
    /// Whether the name was defined there, by the source or otherwise.
    pub defined: bool,
    /// Named by `` `ifdef ``, `` `ifndef ``, `` `elsif `` or `` `undef ``.
    pub by_directive: bool,
}

/// One `` `include `` a reading took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Include {
    /// One-based line of the directive.
    pub line: u32,
    /// The name the directive wrote.
    pub requested: String,
    /// The file it read, by index into [`SourceReading::files`]; `None` when
    /// nothing has that name.
    pub file: Option<u32>,
}

/// One file a reading read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFile {
    /// Its logical path in the bundle, or the identity of a standard header
    /// built into RSpice.
    pub path: String,
    pub built_in: bool,
    /// The zero-based lines a conditional leaves out, as `[first, end)`
    /// runs. A file read twice keeps out what both readings left out.
    pub inactive: Vec<[u32; 2]>,
    /// Its own includes, in the order it writes them.
    pub includes: Vec<Include>,
    /// Where each zero-based line of code starts in the reading's expanded
    /// text, as `[line, at]`, in line order.
    pub anchors: Vec<[u32; 2]>,
}

/// The kinds an outline groups its rows into, in the order the groups are
/// shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OutlineGroup {
    Module,
    Ports,
    Parameters,
    Variables,
    Nets,
    Functions,
}

/// One row of a module's outline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineRow {
    pub group: OutlineGroup,
    pub name: String,
    /// What the declaration says about `name`, in the source's own words.
    pub detail: String,
    /// Where the declaration starts.
    pub place: Place,
    /// One-based line of `place`.
    pub line: u32,
    /// The module, by index into [`SourceReading::modules`].
    pub module: u32,
}

/// A module a reading read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadModule {
    pub name: String,
    /// Where its name is written in its header.
    pub place: Place,
}

/// Something the reading read past: a line the parser could not read, or a
/// preprocessing error that ended a file's reading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingStop {
    pub file: Option<u32>,
    /// One-based; 0 when the stop has no line.
    pub line: u32,
    pub message: String,
    /// Whether the files of the stop's unit have no declarations past it.
    pub ended: bool,
    /// The files read with it, as one unit.
    pub unit: Vec<u32>,
}

/// What the compiler's front end reads in a source and its includes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceReading {
    pub files: Vec<ReadFile>,
    pub macros: Vec<MacroDefinition>,
    /// In file order, then place order.
    pub macro_uses: Vec<MacroUse>,
    pub scopes: Vec<Scope>,
    pub declarations: Vec<Declaration>,
    /// In file order, then place order.
    pub names: Vec<NameUse>,
    /// The names written after a `.`, as a named connection writes them.
    pub members: Vec<NameUse>,
    pub modules: Vec<ReadModule>,
    pub outline: Vec<OutlineRow>,
    pub stops: Vec<ReadingStop>,
}

impl SourceReading {
    /// The file at `path`, compared as the bundle compares paths.
    pub fn file_index(&self, path: &str) -> Option<u32> {
        let wanted = fold_path(path);
        self.files
            .iter()
            .position(|file| fold_path(&file.path) == wanted)
            .and_then(|index| u32::try_from(index).ok())
    }

    pub fn file(&self, index: u32) -> Option<&ReadFile> {
        self.files.get(index as usize)
    }

    fn names_of(&self, file: u32) -> &[NameUse] {
        let start = self.names.partition_point(|name| name.place.file < file);
        let end = self.names.partition_point(|name| name.place.file <= file);
        &self.names[start..end]
    }

    /// The name a user wrote at byte `offset` of `file`, or ending right at
    /// it, with its index into [`Self::names`].
    pub fn name_at(&self, file: u32, offset: usize) -> Option<(usize, &NameUse)> {
        let first = self.names.partition_point(|name| name.place.file < file);
        let names = self.names_of(file);
        let index = names.partition_point(|name| (name.place.end as usize) < offset);
        names[index..]
            .iter()
            .enumerate()
            .take_while(|(_, name)| name.place.start as usize <= offset)
            .find(|(_, name)| name.written() && offset <= name.place.end as usize)
            .map(|(at, name)| (first + index + at, name))
    }

    /// The macro use written at byte `offset` of `file`, or ending right at
    /// it, with its index into [`Self::macro_uses`].
    pub fn macro_use_at(&self, file: u32, offset: usize) -> Option<(usize, &MacroUse)> {
        let index = self
            .macro_uses
            .partition_point(|used| (used.place.file, used.place.end as usize) < (file, offset));
        self.macro_uses
            .get(index)
            .filter(|used| used.place.file == file && used.place.start as usize <= offset)
            .map(|used| (index, used))
    }

    /// The `` `define `` whose name is written at byte `offset` of `file`.
    pub fn macro_defined_at(&self, file: u32, offset: usize) -> Option<(usize, &MacroDefinition)> {
        self.macros.iter().enumerate().find(|(_, definition)| {
            definition.place.file == file
                && definition.place.start as usize <= offset
                && offset <= definition.place.end as usize
        })
    }

    /// Every name that refers to declaration `index`, its declarators
    /// included, in file and place order.
    pub fn references(&self, index: usize) -> impl Iterator<Item = &NameUse> {
        self.names
            .iter()
            .filter(move |name| name.declaration == Some(index as u32))
    }

    /// The declaration named `name` in scope `scope` itself, not around it.
    pub fn declared_in(&self, scope: u32, name: &str) -> Option<usize> {
        self.declarations
            .iter()
            .position(|declaration| declaration.scope == scope && declaration.name == name)
    }

    pub fn is_module_level(&self, scope: u32) -> bool {
        self.scopes
            .get(scope as usize)
            .is_some_and(|scope| scope.module_level)
    }

    /// The scopes around `at`, a place in the expanded text, innermost
    /// first.
    pub fn enclosing_scopes(&self, at: u32) -> Vec<u32> {
        let mut around = self
            .scopes
            .iter()
            .enumerate()
            .filter(|(_, scope)| scope.start <= at && at <= scope.end)
            .map(|(index, scope)| (scope.end - scope.start, index as u32))
            .collect::<Vec<_>>();
        around.sort_unstable();
        around.into_iter().map(|(_, index)| index).collect()
    }

    /// Where zero-based `line` of `file` is read in the expanded text: the
    /// start of the last line of code at or before it.
    pub fn expanded_at(&self, file: u32, line: u32) -> Option<u32> {
        let anchors = &self.file(file)?.anchors;
        let index = anchors.partition_point(|anchor| anchor[0] <= line);
        index.checked_sub(1).map(|index| anchors[index][1])
    }

    /// The declarations visible at `at`, a place in the expanded text,
    /// innermost first, one per name.
    pub fn visible_at(&self, at: u32) -> Vec<&Declaration> {
        let mut seen = BTreeSet::new();
        let mut visible = Vec::new();
        for scope in self.enclosing_scopes(at) {
            for declaration in &self.declarations {
                if declaration.scope == scope && seen.insert(declaration.name.as_str()) {
                    visible.push(declaration);
                }
            }
        }
        visible
    }

    /// The first place `name` is written after a `.`.
    pub fn member_named(&self, name: &str) -> Option<&NameUse> {
        self.members.iter().find(|member| member.name == name)
    }

    /// The outline of `file`: every row of each module whose header it
    /// writes, wherever the row's declaration is written, and the rows it
    /// writes of a module whose header another file writes; grouped in the
    /// groups' order.
    pub fn outline_of(&self, file: u32) -> Vec<&OutlineRow> {
        let mut rows = self
            .outline
            .iter()
            .filter(|row| {
                let header = self
                    .modules
                    .get(row.module as usize)
                    .map(|module| module.place.file);
                header == Some(file) || (row.place.file == file && header != Some(file))
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| row.group);
        rows
    }

    /// The stop that keeps the reading from having read all of `file`.
    pub fn stop_in_unit_of(&self, file: u32) -> Option<&ReadingStop> {
        self.stops.iter().find(|stop| stop.unit.contains(&file))
    }
}

/// `path` as paths compare in a bundle: case folded, with forward slashes.
fn fold_path(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

impl VerilogACompiler {
    /// Read `bundle` as an editor reads it ([`SourceReading`]): its root as
    /// a compile reads it, then each file the root does not reach as a root
    /// of its own. `None` when `control` cancels the reading.
    pub fn read_virtual_source(
        &self,
        bundle: &VirtualSourceBundle,
        limits: VirtualCompileLimits,
        control: &dyn PipelineControl,
    ) -> Option<SourceReading> {
        if control.is_cancelled() {
            return None;
        }
        let limits = match crate::virtual_source::validate_bundle_request(bundle, limits) {
            Ok(limits) => limits,
            Err(error) => {
                let mut builder = Builder::default();
                let file = builder.file(bundle.root_path(), false);
                builder.reading.stops.push(ReadingStop {
                    file: Some(file),
                    line: 0,
                    message: error.to_string(),
                    ended: true,
                    unit: vec![file],
                });
                return Some(builder.finish());
            }
        };
        let provider = ReadingProvider {
            inner: crate::virtual_source::VirtualBundleProvider::new(bundle, limits),
            control,
            missing: RefCell::new(BTreeSet::new()),
        };
        let mut builder = Builder::default();
        for file in bundle.files() {
            builder.file(&file.logical_path, false);
        }
        let mut reached = BTreeSet::new();
        let mut roots = vec![bundle.root_path().to_owned()];
        roots.extend(
            bundle
                .files()
                .iter()
                .map(|file| file.logical_path.clone())
                .filter(|path| fold_path(path) != fold_path(bundle.root_path())),
        );
        for (index, root) in roots.into_iter().enumerate() {
            if reached.contains(&fold_path(&root)) {
                continue;
            }
            let mut preprocessor = self.configured_in_memory_preprocessor();
            preprocessor.recorder = Some(Box::default());
            let result = if index == 0 {
                preprocessor
                    .preprocess_bundle_mapped(&provider, bundle, &bundle.root_paths())
                    .map(|(source, _)| source)
            } else {
                preprocessor.preprocess_provider_root_mapped(&provider, Path::new(&root))
            };
            if control.is_cancelled() {
                return None;
            }
            let recorder = preprocessor.recorder.take().unwrap_or_default();
            for document in &recorder.documents {
                reached.insert(fold_path(&logical(&document.path)));
            }
            let missing = provider.missing.borrow();
            match result {
                Ok(preprocessed) => {
                    builder.unit(&recorder, &preprocessed.source, &missing, control)?;
                }
                Err(error) => builder.failed_unit(&recorder, &missing, &error),
            }
        }
        Some(builder.finish())
    }
}

/// The compile's provider, with an include that names nothing read as an
/// empty file, and the reading's cancellation.
struct ReadingProvider<'a> {
    inner: crate::virtual_source::VirtualBundleProvider<'a>,
    control: &'a dyn PipelineControl,
    /// The stand-in paths of the includes that named nothing.
    missing: RefCell<BTreeSet<String>>,
}

impl SourceProvider for ReadingProvider<'_> {
    fn load_root(&self, requested: &Path) -> Result<SourceDocument, PreprocessorError> {
        self.inner.load_root(requested)
    }

    fn resolve_include(
        &self,
        including_file: Option<&Path>,
        include_paths: &[PathBuf],
        requested: &str,
    ) -> Result<Option<SourceDocument>, PreprocessorError> {
        let found = self
            .inner
            .resolve_include(including_file, include_paths, requested)
            .ok()
            .flatten();
        if found.is_some() || crate::stdlib::builtin_include_document(requested).is_some() {
            return Ok(found);
        }
        let mut missing = self.missing.borrow_mut();
        let stand_in = format!("\0missing/{}/{requested}", missing.len());
        missing.insert(stand_in.clone());
        Ok(Some(SourceDocument::provided(stand_in, String::new())))
    }

    fn checkpoint(&self) -> Result<(), PreprocessorError> {
        if self.control.is_cancelled() {
            Err(PreprocessorError::cancelled())
        } else {
            Ok(())
        }
    }

    fn limits(&self) -> SourceProviderLimits {
        self.inner.limits()
    }
}

fn logical(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A stretch of a unit's expanded text and where it came from.
#[derive(Debug, Clone)]
struct Piece {
    start: usize,
    end: usize,
    document: usize,
    line: usize,
    kind: PieceKind,
}

#[derive(Debug, Clone)]
enum PieceKind {
    /// Copied from the line's text, from this byte of it on.
    Verbatim(usize),
    /// What the macro use at this stretch of the line's text expanded to;
    /// the use, by index into [`SourceReading::macro_uses`].
    Invocation(Range<usize>, Option<u32>),
    /// A line whose expansion could not be traced: only its line is known.
    Line,
}

/// Where a stretch of a unit's expanded text came from.
#[derive(Debug, Clone, Copy)]
enum Origin {
    /// Written there.
    Written(Place, u32),
    /// Out of the macro use of piece `piece`.
    Through(usize),
    /// Somewhere on a line whose expansion could not be traced.
    Line(Place, u32),
}

#[derive(Default)]
struct Builder {
    reading: SourceReading,
    file_index: HashMap<String, u32>,
    /// Each file's inactive lines in each reading of it.
    inactive: HashMap<u32, Vec<BTreeSet<u32>>>,
    /// Where the next unit starts in the reading's expanded text.
    next_base: usize,
    /// Definitions already taken, by place.
    definitions: HashMap<Place, u32>,
}

impl Builder {
    fn file(&mut self, path: &str, built_in: bool) -> u32 {
        let key = fold_path(path);
        if let Some(index) = self.file_index.get(&key) {
            return *index;
        }
        let index = self.reading.files.len() as u32;
        self.reading.files.push(ReadFile {
            path: path.to_owned(),
            built_in,
            inactive: Vec::new(),
            includes: Vec::new(),
            anchors: Vec::new(),
        });
        self.file_index.insert(key, index);
        index
    }

    /// The file of each recorded document; `None` for an include that named
    /// nothing.
    fn documents(&mut self, recorder: &Recorder, missing: &BTreeSet<String>) -> Vec<Option<u32>> {
        recorder
            .documents
            .iter()
            .map(|document| {
                let path = logical(&document.path);
                if missing.contains(&path) {
                    return None;
                }
                let built_in = path.starts_with('@');
                Some(self.file(&path, built_in))
            })
            .collect()
    }

    /// Take what the preprocessor recorded of each file: its inactive lines,
    /// its includes, its line anchors (the first reading of a file), and the
    /// unit's macros and their uses.
    fn files_of(
        &mut self,
        recorder: &Recorder,
        files: &[Option<u32>],
        base: usize,
    ) -> HashMap<(usize, usize), u32> {
        let mut definitions = Vec::with_capacity(recorder.macros.len());
        for recorded in &recorder.macros {
            let definition = files[recorded.document].map(|file| {
                let document = &recorder.documents[recorded.document];
                let (place, line) =
                    stripped_place(document, file, recorded.at, recorded.name.len());
                *self.definitions.entry(place).or_insert_with(|| {
                    self.reading.macros.push(MacroDefinition {
                        name: recorded.name.clone(),
                        params: recorded.params.clone(),
                        body: recorded.body.clone(),
                        place,
                        line,
                    });
                    self.reading.macros.len() as u32 - 1
                })
            });
            definitions.push(definition);
        }
        let mut uses = HashMap::new();
        let mut first_reading = BTreeSet::new();
        for (index, document) in recorder.documents.iter().enumerate() {
            let Some(file) = files[index] else {
                continue;
            };
            let first =
                first_reading.insert(file) && self.reading.files[file as usize].anchors.is_empty();
            self.inactive
                .entry(file)
                .or_default()
                .push(document.inactive.iter().map(|line| *line as u32).collect());
            for used in &document.uses {
                let (place, line) = stripped_place(document, file, used.at, used.len);
                uses.insert((index, used.at), self.reading.macro_uses.len() as u32);
                self.reading.macro_uses.push(MacroUse {
                    name: used.name.clone(),
                    place,
                    line,
                    definition: used
                        .definition
                        .and_then(|definition| definitions[definition]),
                    defined: used.defined,
                    by_directive: used.by_directive,
                });
            }
            if !first {
                continue;
            }
            let document_base = base + recorder.base(index);
            let read = &mut self.reading.files[file as usize];
            read.anchors = document
                .lines
                .iter()
                .map(|line| [line.line as u32, (document_base + line.output) as u32])
                .collect();
            read.includes = document
                .includes
                .iter()
                .map(|include| Include {
                    line: include.line as u32 + 1,
                    requested: include.requested.clone(),
                    file: files.get(include.document).copied().flatten(),
                })
                .collect();
        }
        uses
    }

    /// A unit whose preprocessing ended in `error`: what it recorded of its
    /// files up to there, and why it ended.
    fn failed_unit(
        &mut self,
        recorder: &Recorder,
        missing: &BTreeSet<String>,
        error: &PreprocessorError,
    ) {
        let files = self.documents(recorder, missing);
        let base = self.next_base;
        self.files_of(recorder, &files, base);
        let file = error
            .file
            .as_deref()
            .map(logical)
            .and_then(|path| self.file_index.get(&fold_path(&path)).copied());
        self.reading.stops.push(ReadingStop {
            file,
            line: error.line as u32,
            message: error.message.clone(),
            ended: true,
            unit: unit_files(&files),
        });
    }

    fn unit(
        &mut self,
        recorder: &Recorder,
        expanded: &str,
        missing: &BTreeSet<String>,
        control: &dyn PipelineControl,
    ) -> Option<()> {
        let files = self.documents(recorder, missing);
        let base = self.next_base;
        self.next_base += expanded.len() + 1;
        let uses = self.files_of(recorder, &files, base);
        let pieces = pieces(recorder, &uses);
        let map = UnitMap {
            recorder,
            files: &files,
            pieces,
        };

        let Read {
            tokens,
            text,
            file,
            stop,
        } = read_unit(expanded, control)?;
        let unit = unit_files(&files);
        let file_scope = self.reading.scopes.len() as u32;
        self.reading.scopes.push(Scope {
            start: base as u32,
            end: (base + expanded.len()) as u32,
            module_level: true,
        });
        let (names, members) = self.names(&map, &tokens, &text, base);
        let first_name = self.reading.names.len();
        self.reading.names.extend(names);
        self.reading.members.extend(members);
        if let Some((at, message)) = stop {
            let (place, line) = map
                .point(at)
                .map_or((None, 0), |(place, line)| (Some(place.file), line));
            self.reading.stops.push(ReadingStop {
                file: place,
                line,
                message,
                ended: file.is_none(),
                unit,
            });
        }
        if let Some(file) = file {
            let mut reader = Reader {
                text: &text,
                base,
                map: &map,
                reading: &mut self.reading,
                first_name,
                file_scope,
            };
            for item in &file.items {
                reader.item(item);
            }
            resolve(&mut self.reading, first_name, file_scope);
        }
        Some(())
    }

    /// The names of `tokens` and the names written after a `.`, each placed
    /// where it was written. A name the parser could read as a keyword is
    /// kept only if it turns out to be declared.
    fn names(
        &self,
        map: &UnitMap<'_>,
        tokens: &[Token],
        text: &str,
        base: usize,
    ) -> (Vec<NameUse>, Vec<NameUse>) {
        let mut names = Vec::new();
        let mut members = Vec::new();
        let mut previous = None::<(TokenKind, u32)>;
        let mut attribute = false;
        let mut arguments = HashMap::<usize, HashMap<String, usize>>::new();
        let mut bodies = HashMap::<(u32, String), Vec<Place>>::new();
        for token in tokens {
            let (start, end) = (token.span.start, token.span.end);
            match (previous, token.kind) {
                (Some((TokenKind::LParen, at)), TokenKind::Star) if at == start => attribute = true,
                (Some((TokenKind::Star, at)), TokenKind::RParen) if at == start => {
                    attribute = false
                }
                _ => {}
            }
            let after_dot = previous.is_some_and(|(kind, _)| kind == TokenKind::Dot);
            previous = Some((token.kind, end));
            let named = token.kind == TokenKind::Identifier || token.kind.is_keyword();
            if !named || attribute {
                continue;
            }
            let Some(written) = text.get(start as usize..end as usize) else {
                continue;
            };
            let Some(origin) = map.origin(start as usize, end as usize) else {
                continue;
            };
            let (place, line, through, body) = match origin {
                Origin::Written(place, line) => (place, line, None, Vec::new()),
                Origin::Line(..) => continue,
                Origin::Through(piece) => {
                    let Piece {
                        document,
                        line,
                        kind: PieceKind::Invocation(range, Some(used)),
                        ..
                    } = &map.pieces[piece]
                    else {
                        continue;
                    };
                    let counter = arguments.entry(piece).or_default();
                    let seen = counter.entry(written.to_owned()).or_default();
                    match map.argument(*document, *line, range, written, *seen) {
                        Some((place, line)) => {
                            *seen += 1;
                            (place, line, None, Vec::new())
                        }
                        None => {
                            let macro_use = &self.reading.macro_uses[*used as usize];
                            let body = macro_use.definition.map_or_else(Vec::new, |definition| {
                                bodies
                                    .entry((definition, written.to_owned()))
                                    .or_insert_with(|| {
                                        map.body_places(&self.reading, definition, written)
                                    })
                                    .clone()
                            });
                            (macro_use.place, macro_use.line, Some(*used), body)
                        }
                    }
                }
            };
            let name = NameUse {
                name: written.to_owned(),
                place,
                line,
                at: (base + start as usize) as u32,
                declaration: None,
                through,
                body,
            };
            if after_dot {
                members.push(name);
            } else if token.kind.is_keyword() {
                // Kept only while resolving, below.
                names.push(NameUse {
                    declaration: Some(u32::MAX),
                    ..name
                });
            } else {
                names.push(name);
            }
        }
        (names, members)
    }

    fn finish(mut self) -> SourceReading {
        for (file, readings) in std::mem::take(&mut self.inactive) {
            let mut kept_out = readings.into_iter();
            let Some(first) = kept_out.next() else {
                continue;
            };
            let both = kept_out.fold(first, |left, right| &left & &right);
            let mut runs: Vec<[u32; 2]> = Vec::new();
            for line in both {
                match runs.last_mut() {
                    Some(run) if run[1] == line => run[1] += 1,
                    _ => runs.push([line, line + 1]),
                }
            }
            self.reading.files[file as usize].inactive = runs;
        }
        let reading = &mut self.reading;
        // Names in file and place order, for finding one at a place.
        reading
            .names
            .sort_by_key(|name| (name.place.file, name.place.start, name.at));
        let mut order = (0..reading.macro_uses.len()).collect::<Vec<_>>();
        order.sort_by_key(|index| {
            let place = reading.macro_uses[*index].place;
            (place.file, place.start)
        });
        let mut renumbered = vec![0u32; order.len()];
        for (new, old) in order.iter().enumerate() {
            renumbered[*old] = new as u32;
        }
        let uses = std::mem::take(&mut reading.macro_uses);
        let mut slots = uses.into_iter().map(Some).collect::<Vec<_>>();
        reading.macro_uses = order.iter().filter_map(|old| slots[*old].take()).collect();
        for through in reading
            .names
            .iter_mut()
            .filter_map(|name| name.through.as_mut())
            .chain(
                reading
                    .declarations
                    .iter_mut()
                    .filter_map(|declaration| declaration.through.as_mut()),
            )
        {
            *through = renumbered[*through as usize];
        }
        self.reading
    }
}

fn unit_files(files: &[Option<u32>]) -> Vec<u32> {
    let mut unit = files.iter().flatten().copied().collect::<Vec<_>>();
    unit.sort_unstable();
    unit.dedup();
    unit
}

/// The place of `len` bytes at `at` of `document`'s comment-free text, in
/// `file`, with its one-based line.
fn stripped_place(document: &RecordedDocument, file: u32, at: usize, len: usize) -> (Place, u32) {
    let (start, end) = document.original_range(at, at + len);
    (
        Place {
            file,
            start: start as u32,
            end: end as u32,
        },
        document.stripped_line(at),
    )
}

/// The unit's expanded text in pieces, each traced to where it came from.
fn pieces(recorder: &Recorder, uses: &HashMap<(usize, usize), u32>) -> Vec<Piece> {
    let mut pieces = Vec::new();
    for (index, document) in recorder.documents.iter().enumerate() {
        let base = recorder.base(index);
        for (number, line) in document.lines.iter().enumerate() {
            let start = base + line.output;
            match &line.pieces {
                Some(traced) => {
                    for piece in traced {
                        let (expanded, kind) = match piece {
                            LinePiece::Verbatim { expanded, logical } => {
                                (expanded.clone(), PieceKind::Verbatim(*logical))
                            }
                            LinePiece::Invocation { expanded, logical } => {
                                let at = document.logical_offset(
                                    line.line,
                                    &line.logical,
                                    logical.start,
                                );
                                (
                                    expanded.clone(),
                                    PieceKind::Invocation(
                                        logical.clone(),
                                        uses.get(&(index, at)).copied(),
                                    ),
                                )
                            }
                        };
                        if !expanded.is_empty() {
                            pieces.push(Piece {
                                start: start + expanded.start,
                                end: start + expanded.end,
                                document: index,
                                line: number,
                                kind,
                            });
                        }
                    }
                }
                None => pieces.push(Piece {
                    start,
                    end: start + line.expanded_len,
                    document: index,
                    line: number,
                    kind: PieceKind::Line,
                }),
            }
        }
    }
    pieces.sort_by_key(|piece| piece.start);
    pieces
}

/// A unit's pieces, with the files of its documents.
struct UnitMap<'a> {
    recorder: &'a Recorder,
    files: &'a [Option<u32>],
    pieces: Vec<Piece>,
}

impl UnitMap<'_> {
    fn piece_at(&self, at: usize) -> Option<usize> {
        let index = self.pieces.partition_point(|piece| piece.end <= at);
        self.pieces
            .get(index)
            .filter(|piece| piece.start <= at)
            .map(|_| index)
    }

    /// Where the expanded text from `start` to `end` of the unit came from.
    fn origin(&self, start: usize, end: usize) -> Option<Origin> {
        let index = self.piece_at(start)?;
        let piece = &self.pieces[index];
        let document = &self.recorder.documents[piece.document];
        let file = self.files[piece.document]?;
        let line = &document.lines[piece.line];
        match &piece.kind {
            PieceKind::Verbatim(logical) => {
                if end > piece.end {
                    return None;
                }
                let from = logical + (start - piece.start);
                let to = logical + (end - piece.start);
                let stripped_start = document.logical_offset(line.line, &line.logical, from);
                let stripped_end = document.logical_offset(line.line, &line.logical, to);
                let (original_start, original_end) =
                    document.original_range(stripped_start, stripped_end);
                Some(Origin::Written(
                    Place {
                        file,
                        start: original_start as u32,
                        end: original_end as u32,
                    },
                    document.stripped_line(stripped_start),
                ))
            }
            PieceKind::Invocation(..) => Some(Origin::Through(index)),
            PieceKind::Line => {
                let stripped = document.logical_offset(line.line, &line.logical, 0);
                let original = document.original_offset(stripped) as u32;
                Some(Origin::Line(
                    Place {
                        file,
                        start: original,
                        end: original,
                    },
                    line.line as u32 + 1,
                ))
            }
        }
    }

    /// Where in its document's comment-free text the text at `at` of the
    /// unit was written: for a macro use's expansion, the use, from its
    /// start or, with `past`, from its end.
    fn stripped_at(&self, at: usize, past: bool) -> Option<(usize, usize)> {
        let piece = &self.pieces[self.piece_at(at)?];
        let document = &self.recorder.documents[piece.document];
        let line = &document.lines[piece.line];
        let logical = match &piece.kind {
            PieceKind::Verbatim(logical) => {
                let at = logical + (at - piece.start);
                // A stand-in for an undefined macro's use is the use.
                match line
                    .stand_ins
                    .iter()
                    .find(|stand_in| stand_in.contains(&at))
                {
                    Some(stand_in) if past => stand_in.end,
                    Some(stand_in) => stand_in.start,
                    None => at + usize::from(past),
                }
            }
            PieceKind::Invocation(range, _) if past => range.end,
            PieceKind::Invocation(range, _) => range.start,
            PieceKind::Line => return None,
        };
        Some((
            piece.document,
            document.logical_offset(line.line, &line.logical, logical),
        ))
    }

    /// The text from `start` to `end` of `text`, the unit, as the source
    /// writes it, without its comments: a macro use as written rather than
    /// what it expands to. `None` when the two ends are not written in one
    /// document in order, or when either falls inside what a use expands
    /// to: a part of an expansion is written nowhere, and the use that wrote
    /// it says more than the part.
    fn written(&self, text: &str, start: usize, end: usize) -> Option<&str> {
        if end <= start {
            return None;
        }
        let inside = |at: usize, after: bool| {
            self.piece_at(at).is_some_and(|index| {
                let piece = &self.pieces[index];
                let beyond = if after {
                    text.get(end..piece.end)
                } else {
                    text.get(piece.start..start)
                };
                matches!(piece.kind, PieceKind::Invocation(..))
                    && !beyond.is_some_and(|beyond| beyond.trim().is_empty())
            })
        };
        if inside(start, false) || inside(end - 1, true) {
            return None;
        }
        let (first, from) = self.stripped_at(start, false)?;
        let (last, to) = self.stripped_at(end - 1, true)?;
        let stripped = &self.recorder.documents[first].stripped;
        (first == last && from <= to)
            .then(|| stripped.get(from..to))
            .flatten()
    }

    /// Where the text at `at` of the unit came from, as a point: a macro
    /// use's expansion is placed at the use.
    fn point(&self, at: usize) -> Option<(Place, u32)> {
        let index = self.piece_at(at).or_else(|| {
            // Text between pieces (a line feed) belongs to the piece before.
            self.pieces
                .partition_point(|piece| piece.end <= at)
                .checked_sub(1)
        })?;
        let piece = &self.pieces[index];
        let at = at.clamp(piece.start, piece.end.saturating_sub(1).max(piece.start));
        match self.origin(at, at)? {
            Origin::Written(place, line) | Origin::Line(place, line) => Some((place, line)),
            Origin::Through(_) => {
                let PieceKind::Invocation(range, _) = &piece.kind else {
                    return None;
                };
                let document = &self.recorder.documents[piece.document];
                let line = &document.lines[piece.line];
                let stripped = document.logical_offset(line.line, &line.logical, range.start);
                let file = self.files[piece.document]?;
                let original = document.original_offset(stripped) as u32;
                Some((
                    Place {
                        file,
                        start: original,
                        end: original,
                    },
                    document.stripped_line(stripped),
                ))
            }
        }
    }

    /// Where the `seen`-th use of `word` in a macro use's expansion is
    /// written among the use's arguments, when it is one of their words.
    fn argument(
        &self,
        document: usize,
        line: usize,
        range: &Range<usize>,
        word: &str,
        seen: usize,
    ) -> Option<(Place, u32)> {
        let recorded = &self.recorder.documents[document];
        let file = self.files[document]?;
        let logical = &recorded.lines[line];
        let written = logical.logical.get(range.clone())?;
        let open = written.find('(')?;
        let candidates = words(&written[open..])
            .filter(|(_, candidate)| *candidate == word)
            .map(|(offset, _)| range.start + open + offset)
            .collect::<Vec<_>>();
        let offset = *candidates.get(seen % candidates.len().max(1))?;
        let stripped = recorded.logical_offset(logical.line, &logical.logical, offset);
        let (start, end) = recorded.original_range(stripped, stripped + word.len());
        Some((
            Place {
                file,
                start: start as u32,
                end: end as u32,
            },
            recorded.stripped_line(stripped),
        ))
    }

    /// Every place the body of `definition`, and of the macros its body
    /// uses, writes `word` as a name.
    fn body_places(&self, reading: &SourceReading, definition: u32, word: &str) -> Vec<Place> {
        let mut places = Vec::new();
        let mut visited = BTreeSet::new();
        let mut pending = vec![definition];
        while let Some(index) = pending.pop() {
            if !visited.insert(index) {
                continue;
            }
            let Some(defined) = reading.macros.get(index as usize) else {
                continue;
            };
            let Some((document, at)) = self.definition_text(defined) else {
                continue;
            };
            let file = defined.place.file;
            let text = &document.stripped;
            let start = at + defined.name.len();
            let end = definition_end(text, start);
            for (offset, found) in words(&text[start..end]) {
                let backtick = text[..start + offset].ends_with('`');
                if backtick {
                    pending.extend(
                        reading
                            .macros
                            .iter()
                            .enumerate()
                            .filter(|(_, other)| other.name == found)
                            .map(|(index, _)| index as u32),
                    );
                } else if found == word && !defined.params.iter().any(|param| param == word) {
                    let (from, to) =
                        document.original_range(start + offset, start + offset + found.len());
                    places.push(Place {
                        file,
                        start: from as u32,
                        end: to as u32,
                    });
                }
            }
        }
        places.sort_unstable();
        places.dedup();
        places
    }

    /// The document of this unit that writes `defined`, and where its name
    /// starts in that document's comment-free text.
    fn definition_text(&self, defined: &MacroDefinition) -> Option<(&RecordedDocument, usize)> {
        self.recorder.macros.iter().find_map(|recorded| {
            let document = &self.recorder.documents[recorded.document];
            let file = self.files[recorded.document]?;
            let (start, _) = document.original_range(recorded.at, recorded.at);
            (file == defined.place.file && start as u32 == defined.place.start)
                .then_some((document, recorded.at))
        })
    }
}

/// The end of the `` `define `` text that starts at `start` of `text`: its
/// line, with each line a trailing backslash continues it onto.
fn definition_end(text: &str, start: usize) -> usize {
    let mut end = start;
    loop {
        let line_end = text[end..].find('\n').map_or(text.len(), |feed| end + feed);
        if text[end..line_end].trim_end().ends_with('\\') && line_end < text.len() {
            end = line_end + 1;
        } else {
            return line_end;
        }
    }
}

/// The words of `text` outside its strings, with where each starts.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let bytes = text.as_bytes();
    let mut at = 0;
    let mut in_string = false;
    std::iter::from_fn(move || {
        while at < bytes.len() {
            let byte = bytes[at];
            if in_string {
                match byte {
                    b'\\' => at += 2,
                    b'"' => {
                        in_string = false;
                        at += 1;
                    }
                    _ => at += 1,
                }
                continue;
            }
            if byte == b'"' {
                in_string = true;
                at += 1;
                continue;
            }
            if byte.is_ascii_alphabetic() || byte == b'_' {
                let start = at;
                while at < bytes.len()
                    && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_' || bytes[at] == b'$')
                {
                    at += 1;
                }
                return Some((start, &text[start..at]));
            }
            if byte.is_ascii_digit() || byte == b'$' {
                // A number's letters and a system name are not names.
                while at < bytes.len()
                    && (bytes[at].is_ascii_alphanumeric()
                        || bytes[at] == b'_'
                        || bytes[at] == b'$'
                        || bytes[at] == b'.')
                {
                    at += 1;
                }
                continue;
            }
            at += 1;
        }
        None
    })
}

/// What the lexer and the parser read of a unit.
struct Read {
    tokens: Vec<Token>,
    /// The unit's expanded text with each line they could not read made
    /// blank.
    text: String,
    file: Option<crate::ast::SourceFile>,
    /// Where they first stopped, and why.
    stop: Option<(usize, String)>,
}

/// Why `text` does not lex or parse: where the first mistake is, what it
/// is, and whether it is a construct left open.
struct Failure {
    at: usize,
    message: String,
    unclosed: bool,
}

/// A parse, or why there is none.
type Parsed = Result<crate::ast::SourceFile, Failure>;

/// `text` lexed and parsed, or why it does not read.
fn parse(text: &str) -> (Vec<Token>, Parsed) {
    let source = SourceMap::new().add_source("reading", String::new());
    match Lexer::new(text, source).collect_tokens() {
        Err(error) => (
            Vec::new(),
            Err(Failure {
                at: error.span.start as usize,
                message: error.to_string(),
                unclosed: false,
            }),
        ),
        Ok(tokens) => {
            let parsed = Parser::new(&tokens).reading_syntax_only().parse_all();
            let parsed = parsed.map_err(|errors| {
                let first = errors.first();
                Failure {
                    at: first.map_or(0, |error| error.span.start as usize),
                    message: first
                        .map(|error| error.kind.to_string())
                        .unwrap_or_default(),
                    unclosed: first.is_some_and(|error| {
                        matches!(error.kind, crate::error::ParseErrorKind::Unclosed { .. })
                    }),
                }
            });
            (tokens, parsed)
        }
    }
}

/// The byte range of the line of `text` around `offset`, without its line
/// feed.
fn line_around(text: &str, offset: usize) -> Range<usize> {
    let offset = offset.min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |feed| feed + 1);
    let end = text[start..]
        .find('\n')
        .map_or(text.len(), |feed| start + feed);
    start..end
}

/// The line before the one starting at `start`.
fn line_before(text: &str, start: usize) -> Option<Range<usize>> {
    (start > 0).then(|| line_around(text, start - 1))
}

fn blank(text: &mut String, line: Range<usize>) {
    let blank = " ".repeat(line.len());
    text.replace_range(line, &blank);
}

/// `expanded` lexed and parsed, with the line each mistake is on made blank
/// until the rest reads. The parser often stops a line after the mistake, at
/// the first token that cannot continue a half-written statement, so the
/// line it stops on and the two before it are each tried blank: the first
/// that makes the text read is kept, or else the one that moves the first
/// mistake furthest on. A construct left open is not read past: blanking
/// its first line would only open more. `None` when `control` cancels the
/// reading.
fn read_unit(expanded: &str, control: &dyn PipelineControl) -> Option<Read> {
    let mut text = expanded.to_owned();
    let mut stop = None::<(usize, String)>;
    let mut blanked = BTreeSet::new();
    let (mut tokens, mut parsed) = parse(&text);
    loop {
        let failure = match parsed {
            Ok(file) => {
                return Some(Read {
                    tokens,
                    text,
                    file: Some(file),
                    stop,
                });
            }
            Err(failure) => failure,
        };
        let first = failure.at;
        stop.get_or_insert_with(|| (first, failure.message.clone()));
        if failure.unclosed {
            break;
        }
        let mut chosen = None::<(usize, Range<usize>, String, Vec<Token>, Parsed)>;
        let mut line = Some(line_around(&text, first));
        for _ in 0..3 {
            let Some(candidate) = line.take() else {
                break;
            };
            line = line_before(&text, candidate.start);
            if control.is_cancelled() {
                return None;
            }
            if blanked.contains(&candidate.start) || text[candidate.clone()].trim().is_empty() {
                continue;
            }
            let mut trial = text.clone();
            blank(&mut trial, candidate.clone());
            let (trial_tokens, trial_parsed) = parse(&trial);
            let reach = match &trial_parsed {
                Ok(_) => usize::MAX,
                Err(next) if next.at > first => next.at,
                Err(_) => continue,
            };
            if chosen.as_ref().is_none_or(|(best, ..)| reach > *best) {
                chosen = Some((reach, candidate, trial, trial_tokens, trial_parsed));
            }
            if reach == usize::MAX {
                break;
            }
        }
        match chosen {
            Some((_, line, trial, trial_tokens, trial_parsed)) => {
                blanked.insert(line.start);
                (text, tokens, parsed) = (trial, trial_tokens, trial_parsed);
            }
            None => {
                let line = line_around(&text, first);
                if !blanked.insert(line.start) {
                    break;
                }
                blank(&mut text, line);
                (tokens, parsed) = parse(&text);
            }
        }
    }
    if tokens.is_empty() {
        let source = SourceMap::new().add_source("reading", String::new());
        tokens = Lexer::new(&text, source)
            .collect_tokens()
            .unwrap_or_default();
    }
    Some(Read {
        tokens,
        text,
        file: None,
        stop,
    })
}

/// Every name of the unit whose names start at `first` refers to the
/// declaration around it that declares it; a keyword that does not is no
/// name.
fn resolve(reading: &mut SourceReading, first: usize, file_scope: u32) {
    let mut by_scope = HashMap::<(u32, &str), u32>::new();
    for (index, declaration) in reading.declarations.iter().enumerate() {
        if declaration.scope >= file_scope {
            by_scope
                .entry((declaration.scope, declaration.name.as_str()))
                .or_insert(index as u32);
        }
    }
    // Scopes nest, so those open at a name are a stack.
    let mut scopes = (file_scope as usize..reading.scopes.len()).collect::<Vec<_>>();
    scopes.sort_by_key(|index| {
        (
            reading.scopes[*index].start,
            std::cmp::Reverse(reading.scopes[*index].end),
        )
    });
    let mut open = Vec::<usize>::new();
    let mut next = 0;
    let mut resolved = Vec::with_capacity(reading.names.len() - first);
    for name in &reading.names[first..] {
        while next < scopes.len() && reading.scopes[scopes[next]].start <= name.at {
            while open
                .last()
                .is_some_and(|top| reading.scopes[*top].end < reading.scopes[scopes[next]].start)
            {
                open.pop();
            }
            open.push(scopes[next]);
            next += 1;
        }
        while open
            .last()
            .is_some_and(|top| reading.scopes[*top].end < name.at)
        {
            open.pop();
        }
        resolved.push(
            open.iter()
                .rev()
                .filter(|scope| reading.scopes[**scope].start <= name.at)
                .find_map(|scope| by_scope.get(&(*scope as u32, name.name.as_str())).copied()),
        );
    }
    drop(by_scope);
    let mut kept = Vec::with_capacity(resolved.len());
    for (mut name, declaration) in reading.names.drain(first..).zip(resolved) {
        let keyword = name.declaration == Some(u32::MAX);
        name.declaration = declaration;
        if !keyword || declaration.is_some() {
            kept.push(name);
        }
    }
    reading.names.extend(kept);
}

/// Reads declarations, scopes and outline rows out of a unit's parse.
struct Reader<'a> {
    text: &'a str,
    base: usize,
    map: &'a UnitMap<'a>,
    reading: &'a mut SourceReading,
    /// The unit's first name.
    first_name: usize,
    file_scope: u32,
}

impl Reader<'_> {
    fn item(&mut self, item: &Item) {
        match item {
            Item::Module(module) | Item::ConnectModule(module) => self.module(module),
            Item::Nature(nature) => {
                self.declare(
                    self.file_scope,
                    &nature.name,
                    SymbolKind::Nature,
                    span(nature.span),
                    "nature".to_owned(),
                );
                if let Some(access) = &nature.access {
                    self.declare(
                        self.file_scope,
                        access,
                        SymbolKind::Access,
                        span(nature.span),
                        format!("nature {}", nature.name),
                    );
                }
            }
            Item::Discipline(discipline) => {
                self.declare(
                    self.file_scope,
                    &discipline.name,
                    SymbolKind::Discipline,
                    span(discipline.span),
                    "discipline".to_owned(),
                );
            }
            _ => {}
        }
    }

    /// The text of `span` as the source writes it, macro uses unexpanded,
    /// or as the parser read it where it spans documents or is part of what
    /// a macro use expands to.
    fn slice(&self, span: Span) -> &str {
        let (start, end) = (span.start as usize, span.end as usize);
        self.map
            .written(self.text, start, end)
            .or_else(|| self.text.get(start..end))
            .unwrap_or_default()
            .trim()
    }

    fn scope(&mut self, range: Range<usize>, module_level: bool) -> u32 {
        self.reading.scopes.push(Scope {
            start: (self.base + range.start) as u32,
            end: (self.base + range.end) as u32,
            module_level,
        });
        self.reading.scopes.len() as u32 - 1
    }

    /// Declare `name` in `scope` at its first name inside `within`. A
    /// declaration the parser made up has no such name and is not one.
    fn declare(
        &mut self,
        scope: u32,
        name: &str,
        kind: SymbolKind,
        within: Range<usize>,
        detail: String,
    ) -> Option<usize> {
        if let Some(existing) = self.reading.declarations[..]
            .iter()
            .rposition(|declaration| declaration.scope == scope && declaration.name == name)
        {
            return Some(existing);
        }
        let (start, end) = (
            (self.base + within.start) as u32,
            (self.base + within.end) as u32,
        );
        let names = &self.reading.names[self.first_name..];
        let first = names.partition_point(|name| name.at < start);
        let found = names[first..]
            .iter()
            .take_while(|candidate| candidate.at < end)
            .find(|candidate| candidate.name == name)?;
        self.reading.declarations.push(Declaration {
            name: name.to_owned(),
            kind,
            scope,
            place: found.place,
            line: found.line,
            through: found.through,
            detail,
            description: None,
            arguments: Vec::new(),
        });
        Some(self.reading.declarations.len() - 1)
    }

    fn module(&mut self, module: &Module) {
        let range = span(module.span);
        let declared = self.declare(
            self.file_scope,
            &module.name,
            SymbolKind::Module,
            range.clone(),
            "module".to_owned(),
        );
        let scope = self.scope(range, true);
        if let Some(declared) = declared {
            let place = self.reading.declarations[declared].place;
            self.reading.modules.push(ReadModule {
                name: module.name.to_string(),
                place,
            });
            let index = self.reading.modules.len() as u32 - 1;
            let rows = outline::module_rows(module, self, index);
            self.reading.outline.extend(rows);
        }
        for port in &module.ports {
            let declaration = module
                .port_declarations
                .iter()
                .find(|declaration| declaration.names.contains(&port.name));
            let discipline = declaration
                .and_then(|declaration| declaration.discipline.clone())
                .or_else(|| {
                    module
                        .nets
                        .iter()
                        .filter(|net| net.names.contains(&port.name))
                        .find_map(|net| net.discipline.clone())
                });
            let detail = [
                declaration.map(|declaration| declaration.direction.label().to_owned()),
                discipline.map(|discipline| discipline.to_string()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
            let within = span(port.span);
            let within = if within.is_empty() {
                declaration.map_or(within, |declaration| span(declaration.span))
            } else {
                within
            };
            self.declare(
                scope,
                &port.name,
                SymbolKind::Port,
                within,
                if detail.is_empty() {
                    "port".to_owned()
                } else {
                    detail
                },
            );
        }
        for declaration in &module.port_declarations {
            for name in &declaration.names {
                self.declare(
                    scope,
                    name,
                    SymbolKind::Port,
                    span(declaration.span),
                    declaration.direction.label().to_owned(),
                );
            }
        }
        self.items(scope, module);
        // Read as written, a generate block's declarations are its own
        // scope's, each once, whatever its condition or loop would make of it.
        for construct in &module.generates {
            for block in construct.written_blocks() {
                let inner = self.scope(span(block.span), false);
                self.items(inner, &block.items);
            }
        }
    }

    /// Declare what `module` declares besides its ports in `scope`, and read
    /// its functions and analog blocks.
    fn items(&mut self, scope: u32, module: &Module) {
        for net in &module.nets {
            let detail = net.discipline.as_ref().map_or_else(
                || if net.is_ground { "ground" } else { "net" }.to_owned(),
                ToString::to_string,
            );
            for name in &net.names {
                self.declare(scope, name, SymbolKind::Net, span(net.span), detail.clone());
            }
        }
        let parameters = module
            .parameters
            .iter()
            .map(|parameter| (parameter, "parameter"))
            .chain(
                module
                    .localparams
                    .iter()
                    .map(|parameter| (parameter, "localparam")),
            );
        for (parameter, keyword) in parameters {
            let mut words = vec![
                keyword.to_owned(),
                param_type(parameter.param_type).to_owned(),
            ];
            if let Some(default) = &parameter.default {
                words.push(format!("= {}", self.slice(default.span())));
            }
            if let Some(range) = &parameter.range {
                words.push(self.slice(range.span).to_owned());
            }
            let description = match (&parameter.description, &parameter.units) {
                (Some(description), Some(units)) => Some(format!("{description} ({units})")),
                (Some(description), None) => Some(description.to_string()),
                (None, Some(units)) => Some(format!("In {units}.")),
                (None, None) => None,
            };
            if let Some(index) = self.declare(
                scope,
                &parameter.name,
                SymbolKind::Parameter,
                span(parameter.span),
                words.join(" "),
            ) {
                self.reading.declarations[index].description = description;
            }
        }
        for alias in &module.aliasparams {
            self.declare(
                scope,
                &alias.alias,
                SymbolKind::Parameter,
                span(alias.span),
                format!("aliasparam = {}", alias.target),
            );
        }
        self.variables(scope, &module.variables);
        for declaration in &module.digital_variables {
            let keyword = self
                .slice(declaration.span)
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned();
            for item in &declaration.items {
                self.declare(
                    scope,
                    &item.name,
                    SymbolKind::Variable,
                    span(item.span),
                    keyword.clone(),
                );
            }
        }
        for declaration in &module.digital_nets {
            let keyword = self
                .slice(declaration.span)
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned();
            for item in &declaration.items {
                self.declare(
                    scope,
                    &item.name,
                    SymbolKind::Net,
                    span(declaration.span),
                    keyword.clone(),
                );
            }
        }
        for branch in &module.branches {
            let terminals = if branch.neg.is_empty() {
                format!("branch ({})", branch.pos)
            } else {
                format!("branch ({}, {})", branch.pos, branch.neg)
            };
            self.declare(
                scope,
                &branch.name,
                SymbolKind::Branch,
                span(branch.span),
                terminals,
            );
        }
        for genvar in &module.genvars {
            for name in &genvar.names {
                self.declare(
                    scope,
                    name,
                    SymbolKind::Genvar,
                    span(genvar.span),
                    "genvar".to_owned(),
                );
            }
        }
        for function in &module.functions {
            let range = span(function.span);
            let arguments = function
                .params
                .iter()
                .map(|parameter| parameter.name.to_string())
                .collect::<Vec<_>>();
            if let Some(index) = self.declare(
                scope,
                &function.name,
                SymbolKind::Function,
                range.clone(),
                format!(
                    "analog function {} {}({})",
                    var_type(function.return_type),
                    function.name,
                    arguments.join(", ")
                ),
            ) {
                self.reading.declarations[index].arguments = arguments;
            }
            let inner = self.scope(range.clone(), false);
            for parameter in &function.params {
                let direction = match parameter.direction {
                    crate::ast::ParamDirection::Input => "input",
                    crate::ast::ParamDirection::Output => "output",
                    crate::ast::ParamDirection::Inout => "inout",
                };
                // The parser places an argument at its direction keyword;
                // its name is written after that, inside the function.
                let within = span(parameter.span).start.max(range.start)..range.end;
                self.declare(
                    inner,
                    &parameter.name,
                    SymbolKind::Argument,
                    within,
                    format!("{direction} {}", var_type(parameter.param_type)),
                );
            }
            for parameter in &function.localparams {
                self.declare(
                    inner,
                    &parameter.name,
                    SymbolKind::Parameter,
                    span(parameter.span),
                    format!("localparam {}", param_type(parameter.param_type)),
                );
            }
            self.variables(inner, &function.locals);
            self.block(inner, &function.body);
        }
        for block in [
            &module.analog_block,
            &module.analog_initial,
            &module.analog_final,
        ]
        .into_iter()
        .flatten()
        {
            self.block(scope, block);
        }
    }

    fn variables(&mut self, scope: u32, declarations: &[crate::ast::VariableDecl]) {
        for declaration in declarations {
            for item in &declaration.items {
                let within = match span(item.span) {
                    within if within.is_empty() => span(declaration.span),
                    within => within,
                };
                self.declare(
                    scope,
                    &item.name,
                    SymbolKind::Variable,
                    within,
                    var_type(declaration.var_type).to_owned(),
                );
            }
        }
    }

    fn block(&mut self, scope: u32, block: &AnalogBlock) {
        for statement in &block.statements {
            self.statement(scope, statement);
        }
    }

    /// Named blocks, with what they declare, wherever statements nest.
    fn statement(&mut self, scope: u32, statement: &AnalogStatement) {
        match statement {
            AnalogStatement::Block(block) => {
                let range = span(block.span);
                let inner = if block.name.is_some() || !block.variables.is_empty() {
                    if let Some(name) = &block.name {
                        self.declare(
                            scope,
                            name,
                            SymbolKind::Block,
                            range.clone(),
                            "named block".to_owned(),
                        );
                    }
                    let inner = self.scope(range, false);
                    self.variables(inner, &block.variables);
                    inner
                } else {
                    scope
                };
                for statement in &block.statements {
                    self.statement(inner, statement);
                }
            }
            AnalogStatement::Conditional(conditional) => {
                self.statement(scope, &conditional.then_branch);
                if let Some(otherwise) = &conditional.else_branch {
                    self.statement(scope, otherwise);
                }
            }
            AnalogStatement::Case(case) => {
                for item in &case.items {
                    self.statement(scope, &item.statement);
                }
                if let Some(default) = &case.default {
                    self.statement(scope, default);
                }
            }
            AnalogStatement::For(looped) => self.statement(scope, &looped.body),
            AnalogStatement::While(looped) => self.statement(scope, &looped.body),
            AnalogStatement::Repeat(looped) => self.statement(scope, &looped.body),
            AnalogStatement::EventControl(event) => self.statement(scope, &event.statement),
            AnalogStatement::Contribution(_)
            | AnalogStatement::IndirectContribution(_)
            | AnalogStatement::Assignment(_)
            | AnalogStatement::Call(_)
            | AnalogStatement::Disable(_)
            | AnalogStatement::Null(_) => {}
        }
    }
}

fn span(span: Span) -> Range<usize> {
    span.start as usize..span.end as usize
}

const fn var_type(kind: VarType) -> &'static str {
    match kind {
        VarType::Real => "real",
        VarType::Integer => "integer",
        VarType::String => "string",
    }
}

const fn param_type(kind: crate::ast::ParamType) -> &'static str {
    match kind {
        crate::ast::ParamType::Real => "real",
        crate::ast::ParamType::Integer => "integer",
        crate::ast::ParamType::String => "string",
    }
}

mod outline;

#[cfg(test)]
mod tests;
