//! Revision-bound language index for project-owned Verilog-A sources.
//!
//! The compiler remains the syntax and semantic authority. This index supplies bounded source navigation and conservative
//! refactors: it never edits comments/strings. A Verilog-A name is resolved
//! through its file's [`VerilogASymbols`], so a rename reaches exactly the
//! uses of the declaration under the caret; elsewhere rename is refused
//! whenever a symbol has multiple project-owned definitions.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::SourceEditingParts;
use crate::product::{ContentDigest, ProjectId};
use crate::state::{ProjectSourceBundle, ProjectSourceId};
use crate::workbench::{MessageCatalog, MessageId};

use super::veriloga_catalog::VerilogACatalog;
use super::veriloga_symbols::{VerilogASymbolKind, VerilogASymbols};

const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
const MAX_INDEX_TOKENS: usize = 500_000;
const MAX_RENAME_EDITS: usize = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SourceSymbolKind {
    Module,
    Function,
    Parameter,
    Port,
    Net,
    Discipline,
    Nature,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceSymbol {
    pub name: String,
    pub kind: SourceSymbolKind,
    pub logical_path: String,
    pub byte_range: Range<usize>,
    pub line: usize,
    pub column: usize,
    pub signature: String,
}

/// One occurrence of a name, as Find references lists it: where it is, and
/// the line it sits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SymbolOccurrence {
    pub logical_path: String,
    pub line: usize,
    pub column: usize,
    pub line_preview: String,
}

#[derive(Debug, Clone)]
struct IndexedToken {
    name: String,
    logical_path: String,
    byte_range: Range<usize>,
    line: usize,
    column: usize,
    definition: bool,
    renamable: bool,
}

#[derive(Debug, Clone)]
pub struct LanguageServiceIndex {
    pub project_id: ProjectId,
    pub bundle_id: ProjectSourceId,
    pub bundle_revision: u64,
    pub closure_digest: ContentDigest,
    symbols: Vec<SourceSymbol>,
    tokens: Vec<IndexedToken>,
    sources: BTreeMap<String, String>,
    /// Each Verilog-A file's own reading, by path key.
    veriloga: BTreeMap<String, VerilogASymbols>,
}

/// An open Rename symbol: the index it was opened against, the name under
/// the caret, and the new name being typed, with what renaming to it would
/// do, worked out once for each new name.
#[derive(Debug, Clone)]
pub struct SourceLanguageToolsState {
    pub index: LanguageServiceIndex,
    pub active_path: String,
    /// The character the name was taken from.
    pub caret: usize,
    pub query: String,
    pub replacement: String,
    /// Why the last Rename was refused, until the name is edited.
    pub error: Option<String>,
    planned: Option<(String, Result<SourceRenamePlan, String>)>,
    /// Whether the index's closure digest is the bundle's, taken once: the
    /// index is of one revision, and the bundle at another is never it.
    digest_matches: Option<bool>,
}

/// What a rename does: one row to each line it changes, and how many places
/// in how many files it rewrites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceRenamePlan {
    pub(crate) rows: Vec<crate::workbench::documents::netlist_document::references::RenameRow>,
    pub(crate) places: usize,
    pub(crate) files: usize,
}

impl SourceLanguageToolsState {
    /// The new name as written, without the space around it.
    pub fn new_name(&self) -> &str {
        self.replacement.trim()
    }

    /// Whether no new name is written, or the one written is the old one.
    pub fn unchanged(&self) -> bool {
        self.new_name().is_empty() || self.new_name() == self.query
    }

    /// Whether the index still reads `bundle` as it stands, in the project
    /// `project_id`.
    pub(crate) fn reads(&mut self, project_id: ProjectId, bundle: &ProjectSourceBundle) -> bool {
        let index = &self.index;
        if index.project_id != project_id
            || index.bundle_id != bundle.id()
            || index.bundle_revision != bundle.revision().get()
        {
            return false;
        }
        *self
            .digest_matches
            .get_or_insert_with(|| index.closure_digest == bundle.closure_digest())
    }

    /// What renaming to the new name does, or why it refuses.
    /// The plan is worked out in the words of `messages`, the catalogue
    /// the form is shown in.
    pub(crate) fn plan(&mut self, messages: MessageCatalog) -> &Result<SourceRenamePlan, String> {
        let new_name = self.new_name().to_owned();
        if self
            .planned
            .as_ref()
            .is_some_and(|(planned, _)| *planned != new_name)
        {
            self.planned = None;
        }
        let (index, path, caret, name) = (&self.index, &self.active_path, self.caret, &self.query);
        &self
            .planned
            .get_or_insert_with(|| {
                let plan = index.rename_plan_at(messages, path, caret, name, &new_name);
                (new_name.clone(), plan)
            })
            .1
    }
}

pub fn open_language_tools_in_bundle(
    parts: &mut SourceEditingParts<'_>,
    bundle_id: crate::state::ProjectSourceId,
    active_path: &str,
    caret_char_index: usize,
) -> Result<(), String> {
    let messages = parts.wb.messages();
    if !super::source_bundle_contains_document(parts, bundle_id, active_path) {
        return Err(messages.format(MessageId::SourceNotInProject, &[("file", active_path)]));
    }
    let bundle = parts
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id)
        .ok_or_else(|| messages.text(MessageId::SourceRemoved))?;
    let active_path = bundle
        .retained_logical_path(active_path)
        .ok_or_else(|| messages.format(MessageId::SourceNotInProject, &[("file", active_path)]))?
        .to_owned();
    let index = LanguageServiceIndex::build(parts.model.workspace.content.project.id(), bundle)
        .map_err(|limit| limit.words(messages))?;
    let query = index
        .symbol_at(&active_path, caret_char_index)
        .unwrap_or_default()
        .to_owned();
    parts.code.language_tools = Some(SourceLanguageToolsState {
        index,
        active_path,
        caret: caret_char_index,
        query,
        replacement: String::new(),
        error: None,
        planned: None,
        digest_matches: None,
    });
    Ok(())
}

pub fn commit_language_rename(parts: &mut SourceEditingParts<'_>) -> Result<String, String> {
    let messages = parts.wb.messages();
    let state = current_language_transaction(parts)?;
    let replacements = state.index.rename_preview_at(
        messages,
        &state.active_path,
        state.caret,
        &state.query,
        state.new_name(),
    )?;
    if let Some((logical_path, _)) = replacements.iter().find(|(logical_path, _)| {
        !super::source_files::source_bundle_document_is_editable_in(
            parts.model,
            parts.code,
            parts.platform,
            state.index.bundle_id,
            logical_path,
        )
    }) {
        return Err(messages.format(MessageId::SourceRenameReadOnly, &[("file", logical_path)]));
    }
    let (occurrences, _) =
        state
            .index
            .rename_extent_at(&state.active_path, state.caret, &state.query);
    let changed_files = {
        parts.code.source_edit_history.replace(
            &mut parts.model.workspace.content,
            state.index.bundle_id,
            replacements,
            messages,
        )?
    };
    super::veriloga::invalidate_veriloga_evidence_in(
        parts.model,
        parts.code,
        state.index.bundle_id,
    );
    let message = messages.format(
        MessageId::SourceRenamed,
        &[
            ("old", &state.query),
            ("new", state.new_name()),
            (
                "extent",
                &extent_words(messages, occurrences, changed_files),
            ),
        ],
    );
    // The rename is the form's one transaction: done, the form is closed.
    parts.code.language_tools = None;
    parts.wb.prompt(message.clone());
    Ok(message)
}

/// "3 occurrences in 2 files", for the rename form and its receipt.
pub fn extent_words(messages: MessageCatalog, occurrences: usize, files: usize) -> String {
    messages.format(
        MessageId::SourceExtent,
        &[
            (
                "occurrences",
                &messages.counted(
                    occurrences,
                    MessageId::CountOneOccurrence,
                    MessageId::CountOccurrences,
                ),
            ),
            (
                "files",
                &messages.counted(files, MessageId::CountOneFile, MessageId::CountFiles),
            ),
        ],
    )
}

fn current_language_transaction(
    parts: &SourceEditingParts<'_>,
) -> Result<SourceLanguageToolsState, String> {
    let messages = parts.wb.messages();
    let state = parts
        .code
        .language_tools
        .clone()
        .ok_or_else(|| messages.text(MessageId::SourceRenameClosed))?;
    if let Some(reason) = super::source_file_mutation_block_reason(parts) {
        return Err(reason);
    }
    if !super::source_files::source_bundle_document_is_editable_in(
        parts.model,
        parts.code,
        parts.platform,
        state.index.bundle_id,
        &state.active_path,
    ) {
        return Err(messages.format(
            MessageId::SourceRenameReadOnly,
            &[("file", &state.active_path)],
        ));
    }
    let bundle = parts
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(state.index.bundle_id)
        .ok_or_else(|| messages.text(MessageId::SourceRemoved))?;
    if !state
        .index
        .is_current(parts.model.workspace.content.project.id(), bundle)
    {
        return Err(messages.text(MessageId::SourceRenameSourceChanged));
    }
    Ok(state)
}

/// Format document over a project source: the formatter's whole-document
/// edit, applied in place and stated on the status bar.
///
/// The editor's Format document used to open the language-tools dialog on
/// its code actions instead, leaving the user to find and apply the format
/// there. A read-only source, or one the formatter refuses to touch because
/// it does not parse, says why instead of changing anything.
pub fn format_language_document(
    parts: &mut SourceEditingParts<'_>,
    bundle_id: ProjectSourceId,
    logical_path: &str,
) -> Result<String, String> {
    let messages = parts.wb.messages();
    if let Some(reason) = super::source_file_mutation_block_reason(parts) {
        return Err(reason);
    }
    if !super::source_files::source_bundle_document_is_editable_in(
        parts.model,
        parts.code,
        parts.platform,
        bundle_id,
        logical_path,
    ) {
        return Err(messages.format(MessageId::SourceFormatReadOnly, &[("file", logical_path)]));
    }
    let source = parts
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id)
        .and_then(|bundle| {
            bundle_documents(bundle)
                .find(|(path, _)| crate::state::project_source_paths_equal(path, logical_path))
                .map(|(_, source)| source.to_owned())
        })
        .ok_or_else(|| messages.format(MessageId::SourceNotInProject, &[("file", logical_path)]))?;
    let formatted = formatted_source(messages, logical_path, &source)?;
    let message = if formatted == source {
        messages.format(MessageId::SourceAlreadyFormatted, &[("file", logical_path)])
    } else {
        write_language_document(parts, bundle_id, logical_path, formatted)?;
        messages.format(MessageId::SourceFormatted, &[("file", logical_path)])
    };
    parts.wb.prompt(message.clone());
    Ok(message)
}

/// The formatter's whole-document edit, or why the source is refused:
/// trailing blanks removed outside string literals, one final line break,
/// and the Verilog-A laid out by its block structure.
fn formatted_source(
    messages: MessageCatalog,
    logical_path: &str,
    source: &str,
) -> Result<String, String> {
    validate_source_for_formatting(messages, logical_path, source)?;
    let protected = protected_string_lines(source);
    let normalized = normalize_source_whitespace(source, &protected).0;
    Ok(super::veriloga_format::format_source(&normalized))
}

#[cfg(test)]
pub(super) fn formatted_verilog_a(logical_path: &str, source: &str) -> Result<String, String> {
    formatted_source(
        MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        logical_path,
        source,
    )
}

fn write_language_document(
    parts: &mut SourceEditingParts<'_>,
    bundle_id: ProjectSourceId,
    logical_path: &str,
    replacement: String,
) -> Result<(), String> {
    let messages = parts.wb.messages();
    parts.code.source_edit_history.replace(
        &mut parts.model.workspace.content,
        bundle_id,
        vec![(logical_path.to_owned(), replacement)],
        messages,
    )?;
    super::veriloga::invalidate_veriloga_evidence_in(parts.model, parts.code, bundle_id);
    Ok(())
}

/// Why a source is too large to index: its files come to more than
/// [`MAX_INDEX_BYTES`], or write more than [`MAX_INDEX_TOKENS`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexLimit {
    /// The files' size, in bytes.
    Bytes(usize),
    Names,
}

impl IndexLimit {
    /// What the limit refuses, in the reader's words.
    pub(crate) fn words(self, messages: MessageCatalog) -> String {
        match self {
            Self::Bytes(bytes) => messages.format(
                MessageId::SourceIndexTooLarge,
                &[
                    ("bytes", &bytes.to_string()),
                    ("limit", &MAX_INDEX_BYTES.to_string()),
                ],
            ),
            Self::Names => messages.format(
                MessageId::SourceIndexTooManyNames,
                &[("limit", &MAX_INDEX_TOKENS.to_string())],
            ),
        }
    }
}

impl LanguageServiceIndex {
    pub(crate) fn build(
        project_id: ProjectId,
        bundle: &ProjectSourceBundle,
    ) -> Result<Self, IndexLimit> {
        let documents = bundle_documents(bundle).collect::<Vec<_>>();
        let total_bytes = documents
            .iter()
            .map(|(_, source)| source.len())
            .sum::<usize>();
        if total_bytes > MAX_INDEX_BYTES {
            return Err(IndexLimit::Bytes(total_bytes));
        }
        let mut symbols = Vec::new();
        let mut tokens = Vec::new();
        let mut sources = BTreeMap::new();
        let mut veriloga = BTreeMap::new();
        for (logical_path, source) in documents {
            let mut document_tokens = lex_veriloga_identifiers(logical_path, source);
            let definitions = verilog_definitions(logical_path, source, &document_tokens);
            let definition_ranges = definitions
                .iter()
                .map(|symbol| (symbol.byte_range.start, symbol.byte_range.end))
                .collect::<BTreeSet<_>>();
            for token in &mut document_tokens {
                token.definition =
                    definition_ranges.contains(&(token.byte_range.start, token.byte_range.end));
                token.renamable = true;
            }
            symbols.extend(definitions);
            tokens.extend(document_tokens);
            veriloga.insert(
                crate::state::project_source_path_key(logical_path),
                VerilogASymbols::read(source),
            );
            sources.insert(
                crate::state::project_source_path_key(logical_path),
                source.to_owned(),
            );
            if tokens.len() > MAX_INDEX_TOKENS {
                return Err(IndexLimit::Names);
            }
        }
        symbols.sort_by(|left, right| {
            (&left.logical_path, left.byte_range.start, &left.name).cmp(&(
                &right.logical_path,
                right.byte_range.start,
                &right.name,
            ))
        });
        Ok(Self {
            project_id,
            bundle_id: bundle.id(),
            bundle_revision: bundle.revision().get(),
            closure_digest: bundle.closure_digest(),
            symbols,
            tokens,
            sources,
            veriloga,
        })
    }

    pub(crate) fn is_current(&self, project_id: ProjectId, bundle: &ProjectSourceBundle) -> bool {
        self.project_id == project_id
            && self.bundle_id == bundle.id()
            && self.bundle_revision == bundle.revision().get()
            && self.closure_digest == bundle.closure_digest()
    }

    pub(crate) fn document_symbols(&self, logical_path: &str) -> Vec<&SourceSymbol> {
        self.symbols
            .iter()
            .filter(|symbol| {
                crate::state::project_source_paths_equal(&symbol.logical_path, logical_path)
            })
            .collect()
    }

    pub(crate) fn symbol_at(&self, logical_path: &str, char_index: usize) -> Option<&str> {
        let source = self.source_for_path(logical_path)?;
        let byte_index = char_to_byte(source, char_index);
        self.tokens
            .iter()
            .find(|token| {
                crate::state::project_source_paths_equal(&token.logical_path, logical_path)
                    && (token.byte_range.contains(&byte_index)
                        || token.byte_range.end == byte_index)
            })
            .map(|token| token.name.as_str())
    }

    pub(crate) fn definitions(&self, name: &str) -> Vec<&SourceSymbol> {
        self.symbols
            .iter()
            .filter(|symbol| symbol.name == name)
            .collect()
    }

    pub(crate) fn references(&self, name: &str) -> Vec<SymbolOccurrence> {
        self.tokens
            .iter()
            .filter(|token| token.name == name)
            .map(|token| SymbolOccurrence {
                logical_path: token.logical_path.clone(),
                line: token.line,
                column: token.column,
                line_preview: self
                    .source_for_path(&token.logical_path)
                    .map_or_else(String::new, |source| {
                        source_line_preview(source, token.line)
                    }),
            })
            .collect()
    }

    /// What a rename of `name` rewrites: its occurrences outside comments and
    /// strings, and the files they sit in.
    pub fn rename_extent(&self, name: &str) -> (usize, usize) {
        let occurrences = self
            .tokens
            .iter()
            .filter(|token| token.name == name && token.renamable);
        let files = occurrences
            .clone()
            .map(|token| crate::state::project_source_path_key(&token.logical_path))
            .collect::<BTreeSet<_>>();
        (occurrences.count(), files.len())
    }

    pub(crate) fn rename_preview(
        &self,
        messages: MessageCatalog,
        name: &str,
        replacement: &str,
    ) -> Result<Vec<(String, String)>, String> {
        if !valid_identifier(replacement) || language_keyword(replacement) {
            return Err(messages.format(MessageId::SourceRenameNotAName, &[("name", replacement)]));
        }
        let definitions = self.definitions(name);
        if definitions.is_empty() {
            return Err(messages.format(MessageId::SourceNoDefinition, &[("name", name)]));
        }
        if definitions.len() != 1 {
            return Err(messages.format(
                MessageId::SourceRenameDefinedTwice,
                &[("name", name), ("count", &definitions.len().to_string())],
            ));
        }
        let occurrences = self
            .tokens
            .iter()
            .filter(|token| token.name == name && token.renamable)
            .collect::<Vec<_>>();
        if occurrences.is_empty() {
            return Err(messages.format(MessageId::SourceRenameNothingToChange, &[("name", name)]));
        }
        if occurrences.len() > MAX_RENAME_EDITS {
            return Err(too_many_edits(messages));
        }
        let mut by_path = BTreeMap::<&str, Vec<&IndexedToken>>::new();
        for occurrence in occurrences {
            by_path
                .entry(&occurrence.logical_path)
                .or_default()
                .push(occurrence);
        }
        let mut replacements = Vec::with_capacity(by_path.len());
        for (path, mut edits) in by_path {
            let mut source = self
                .source_for_path(path)
                .ok_or_else(|| messages.format(MessageId::SourceNotInProject, &[("file", path)]))?
                .clone();
            edits.sort_by_key(|token| std::cmp::Reverse(token.byte_range.start));
            for edit in edits {
                source.replace_range(edit.byte_range.clone(), replacement);
            }
            replacements.push((path.to_owned(), source));
        }
        Ok(replacements)
    }

    /// The definition of the name at `char_index` of `logical_path`: the
    /// declaration a Verilog-A name refers to, or the name's only or first
    /// indexed definition.
    pub(crate) fn definition_at(
        &self,
        logical_path: &str,
        char_index: usize,
        name: &str,
    ) -> Option<SymbolPlace> {
        if let Some(target) = self.veriloga_target(logical_path, char_index, name) {
            let source = self.source_for_path(&target.logical_path)?;
            let place = self.veriloga_symbols(&target.logical_path)?;
            let declaration = place.declaration(target.declaration)?;
            let (line, column) = place_of(source, declaration.name_range.start);
            return Some(SymbolPlace {
                logical_path: target.logical_path,
                line,
                column,
            });
        }
        let definitions = self.definitions(name);
        definitions
            .iter()
            .find(|symbol| {
                crate::state::project_source_paths_equal(&symbol.logical_path, logical_path)
            })
            .or_else(|| definitions.first())
            .map(|symbol| SymbolPlace {
                logical_path: symbol.logical_path.clone(),
                line: symbol.line,
                column: symbol.column,
            })
    }

    /// Every use of the name at `char_index` of `logical_path`, in file and
    /// text order. A Verilog-A name that resolves lists the uses of its
    /// declaration alone.
    pub(crate) fn references_at(
        &self,
        logical_path: &str,
        char_index: usize,
        name: &str,
    ) -> Vec<SymbolOccurrence> {
        let Some(target) = self.veriloga_target(logical_path, char_index, name) else {
            return self.references(name);
        };
        self.veriloga_sites(&target, name)
            .into_iter()
            .flat_map(|(path, ranges)| {
                let source = self.source_for_path(&path).cloned().unwrap_or_default();
                ranges.into_iter().map(move |range| {
                    let (line, column) = place_of(&source, range.start);
                    SymbolOccurrence {
                        logical_path: path.clone(),
                        line,
                        column,
                        line_preview: source_line_preview(&source, line),
                    }
                })
            })
            .collect()
    }

    /// What a rename of the name at `char_index` of `logical_path` rewrites:
    /// its uses and the files they sit in.
    pub(crate) fn rename_extent_at(
        &self,
        logical_path: &str,
        char_index: usize,
        name: &str,
    ) -> (usize, usize) {
        match self.veriloga_target(logical_path, char_index, name) {
            Some(target) => {
                let sites = self.veriloga_sites(&target, name);
                (
                    sites.iter().map(|(_, ranges)| ranges.len()).sum(),
                    sites.len(),
                )
            }
            None => self.rename_extent(name),
        }
    }

    /// What a rename of the name at `char_index` of `logical_path` to
    /// `replacement` does: each line it changes, before and after, and how
    /// many places in how many files; or why it refuses.
    pub(crate) fn rename_plan_at(
        &self,
        messages: MessageCatalog,
        logical_path: &str,
        char_index: usize,
        name: &str,
        replacement: &str,
    ) -> Result<SourceRenamePlan, String> {
        use crate::workbench::documents::netlist_document::references::RenameRow;
        let changed =
            self.rename_preview_at(messages, logical_path, char_index, name, replacement)?;
        let (places, _) = self.rename_extent_at(logical_path, char_index, name);
        let mut rows = Vec::new();
        for (path, after) in &changed {
            let before = self.source_for_path(path).map_or("", String::as_str);
            // A rename rewrites names, never line breaks: line for line.
            rows.extend(
                before
                    .lines()
                    .zip(after.lines())
                    .enumerate()
                    .filter(|(_, (was, is))| was != is)
                    .map(|(at, (was, is))| RenameRow {
                        file: path.clone(),
                        line: at + 1,
                        before: was.trim().to_owned(),
                        after: is.trim().to_owned(),
                    }),
            );
        }
        Ok(SourceRenamePlan {
            rows,
            places,
            files: changed.len(),
        })
    }

    /// The new text of every file a rename of the name at `char_index` of
    /// `logical_path` changes, or why it is refused.
    pub(crate) fn rename_preview_at(
        &self,
        messages: MessageCatalog,
        logical_path: &str,
        char_index: usize,
        name: &str,
        replacement: &str,
    ) -> Result<Vec<(String, String)>, String> {
        let refused = |id, name: &str| messages.format(id, &[("name", name)]);
        if !valid_identifier(replacement) {
            return Err(refused(MessageId::SourceRenameNotAName, replacement));
        }
        let catalog = VerilogACatalog::get();
        if rspice_veriloga::language_catalog::is_reserved_word(replacement) {
            return Err(refused(MessageId::SourceRenameReservedWord, replacement));
        }
        if catalog.reserves(replacement) {
            return Err(refused(MessageId::SourceRenameBuiltIn, replacement));
        }
        if catalog.reserves(name)
            && self
                .veriloga_target(logical_path, char_index, name)
                .is_none()
        {
            return Err(refused(MessageId::SourceRenamePartOfLanguage, name));
        }
        let symbols = self.veriloga_symbols(logical_path).ok_or_else(|| {
            messages.format(MessageId::SourceNotInProject, &[("file", logical_path)])
        })?;
        let Some(target) = self.veriloga_target(logical_path, char_index, name) else {
            return self.rename_unresolved(messages, logical_path, symbols, name, replacement);
        };
        self.veriloga_rename_refusal(messages, &target, name, replacement)?;
        let sites = self.veriloga_sites(&target, name);
        if sites.iter().map(|(_, ranges)| ranges.len()).sum::<usize>() > MAX_RENAME_EDITS {
            return Err(too_many_edits(messages));
        }
        let mut replacements = Vec::with_capacity(sites.len());
        for (path, ranges) in sites {
            let mut source = self
                .source_for_path(&path)
                .ok_or_else(|| messages.format(MessageId::SourceNotInProject, &[("file", &path)]))?
                .clone();
            for range in ranges.into_iter().rev() {
                source.replace_range(range, replacement);
            }
            replacements.push((path, source));
        }
        Ok(replacements)
    }

    /// A rename of a name the file on screen does not declare. A fragment
    /// that is included into a module cannot be read by itself, so the name
    /// is followed by the text alone, and only when the bundle holds one
    /// definition of it. A whole file that does not read is refused: where
    /// its scopes begin and end is unknown.
    fn rename_unresolved(
        &self,
        messages: MessageCatalog,
        logical_path: &str,
        symbols: &VerilogASymbols,
        name: &str,
        replacement: &str,
    ) -> Result<Vec<(String, String)>, String> {
        if let Some((line, reason)) = symbols.unreadable()
            && self.has_a_module(logical_path)
        {
            return Err(messages.format(
                MessageId::SourceRenameUnreadable,
                &[("line", &line.to_string()), ("reason", reason)],
            ));
        }
        self.rename_preview(messages, name, replacement)
    }

    fn has_a_module(&self, logical_path: &str) -> bool {
        self.tokens.iter().any(|token| {
            token.name == "module"
                && crate::state::project_source_paths_equal(&token.logical_path, logical_path)
        })
    }

    fn veriloga_symbols(&self, logical_path: &str) -> Option<&VerilogASymbols> {
        self.veriloga
            .get(&crate::state::project_source_path_key(logical_path))
    }

    /// The declaration the Verilog-A name at `char_index` refers to.
    fn veriloga_target(
        &self,
        logical_path: &str,
        char_index: usize,
        name: &str,
    ) -> Option<VerilogATarget> {
        let symbols = self.veriloga_symbols(logical_path)?;
        let source = self.source_for_path(logical_path)?;
        let written = symbols
            .name_at(char_to_byte(source, char_index))
            .filter(|written| written.name == name)?;
        Some(VerilogATarget {
            logical_path: logical_path.to_owned(),
            declaration: written.declaration?,
        })
    }

    /// Every place `target` is written, by file, each file's ranges in text
    /// order: its uses in its own file and, for a declaration a whole module
    /// or file can see, the names another file of the bundle leaves
    /// undeclared. Such a file is a fragment included where the name is
    /// declared.
    fn veriloga_sites(
        &self,
        target: &VerilogATarget,
        name: &str,
    ) -> Vec<(String, Vec<Range<usize>>)> {
        let Some(symbols) = self.veriloga_symbols(&target.logical_path) else {
            return Vec::new();
        };
        let mut sites = vec![(
            target.logical_path.clone(),
            symbols
                .references(target.declaration)
                .map(|written| written.range.clone())
                .collect::<Vec<_>>(),
        )];
        let module_wide = symbols
            .declaration(target.declaration)
            .is_some_and(|declaration| symbols.is_module_level(declaration.scope));
        if module_wide {
            for (path, other) in self.veriloga_documents() {
                if crate::state::project_source_paths_equal(path, &target.logical_path) {
                    continue;
                }
                let undeclared = other
                    .names()
                    .iter()
                    .filter(|written| written.name == name && written.declaration.is_none())
                    .map(|written| written.range.clone())
                    .collect::<Vec<_>>();
                if !undeclared.is_empty() {
                    sites.push((path.to_owned(), undeclared));
                }
            }
        }
        sites
    }

    /// Every Verilog-A file's logical path and its reading.
    fn veriloga_documents(&self) -> impl Iterator<Item = (&str, &VerilogASymbols)> {
        let mut paths = BTreeMap::new();
        for token in &self.tokens {
            paths
                .entry(crate::state::project_source_path_key(&token.logical_path))
                .or_insert(token.logical_path.as_str());
        }
        paths
            .into_iter()
            .filter_map(|(key, path)| self.veriloga.get(&key).map(|symbols| (path, symbols)))
    }

    /// Why renaming `target` to `replacement` would change what the source
    /// means, when it would.
    fn veriloga_rename_refusal(
        &self,
        messages: MessageCatalog,
        target: &VerilogATarget,
        name: &str,
        replacement: &str,
    ) -> Result<(), String> {
        let Some(symbols) = self.veriloga_symbols(&target.logical_path) else {
            return Ok(());
        };
        let Some(declaration) = symbols.declaration(target.declaration) else {
            return Ok(());
        };
        if symbols
            .declared_in(declaration.scope, replacement)
            .is_some()
        {
            return Err(messages.format(
                MessageId::SourceRenameDeclaredBeside,
                &[("new", replacement), ("name", name)],
            ));
        }
        // A use of the name that an inner declaration of the new name would
        // take over.
        for written in symbols.references(target.declaration) {
            let shadowed = symbols
                .enclosing_scopes(written.range.start)
                .take_while(|scope| *scope != declaration.scope)
                .any(|scope| symbols.declared_in(scope, replacement).is_some());
            if shadowed {
                return Err(messages.format(
                    MessageId::SourceRenameWouldHide,
                    &[
                        ("new", replacement),
                        ("name", name),
                        ("line", &written.line.to_string()),
                    ],
                ));
            }
        }
        // A use of the new name that the renamed declaration would take over.
        for written in symbols
            .names()
            .iter()
            .filter(|written| written.name == replacement)
        {
            let captured = symbols
                .enclosing_scopes(written.range.start)
                .take_while(|scope| symbols.declared_in(*scope, replacement).is_none())
                .any(|scope| scope == declaration.scope);
            if captured {
                return Err(messages.format(
                    MessageId::SourceRenameWouldCapture,
                    &[
                        ("line", &written.line.to_string()),
                        ("new", replacement),
                        ("name", name),
                    ],
                ));
            }
        }
        // A port or parameter written after a `.` in an instance names the
        // declaration from outside, where its scope cannot be told.
        if matches!(
            declaration.kind,
            VerilogASymbolKind::Port | VerilogASymbolKind::Parameter
        ) {
            for (path, other) in self.veriloga_documents() {
                if let Some(member) = other.member_named(name) {
                    return Err(messages.format(
                        MessageId::SourceRenameConnectedByName,
                        &[
                            ("name", name),
                            ("file", path),
                            ("line", &member.line.to_string()),
                        ],
                    ));
                }
            }
        }
        // A file that leaves the name undeclared means one module's, and
        // more than one module of the bundle may declare it.
        let module_wide = symbols.is_module_level(declaration.scope);
        let leaves_undeclared = self.veriloga_documents().any(|(path, other)| {
            !crate::state::project_source_paths_equal(path, &target.logical_path)
                && other
                    .names()
                    .iter()
                    .any(|written| written.name == name && written.declaration.is_none())
        });
        if module_wide && leaves_undeclared {
            let candidates = self
                .veriloga_documents()
                .flat_map(|(_, other)| {
                    other.declarations().iter().filter(move |candidate| {
                        candidate.name == name && other.is_module_level(candidate.scope)
                    })
                })
                .count();
            if candidates > 1 {
                return Err(messages.format(
                    MessageId::SourceRenameUndeclaredUse,
                    &[("name", name), ("count", &candidates.to_string())],
                ));
            }
        }
        Ok(())
    }

    fn source_for_path(&self, logical_path: &str) -> Option<&String> {
        self.sources
            .get(&crate::state::project_source_path_key(logical_path))
    }
}

/// A place a definition is written: one-based line and column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SymbolPlace {
    pub logical_path: String,
    pub line: usize,
    pub column: usize,
}

/// The declaration a Verilog-A name resolves to, in the file it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VerilogATarget {
    logical_path: String,
    declaration: usize,
}

/// The one-based line and character column of byte `offset`.
fn place_of(source: &str, offset: usize) -> (usize, usize) {
    let before = &source[..offset.min(source.len())];
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    (
        before.matches('\n').count() + 1,
        before[line_start..].chars().count() + 1,
    )
}

/// Why a Verilog-A source cannot be laid out: it does not lex. Layout is read
/// from the tokens and keeps them all, so it needs no more than that they
/// read: a header of macros is no module, and a module's directives are not
/// yet expanded here.
fn validate_source_for_formatting(
    messages: MessageCatalog,
    logical_path: &str,
    source: &str,
) -> Result<(), String> {
    let mut source_map = rspice_veriloga::SourceMap::new();
    let source_id = source_map.add_source_mut(logical_path, source);
    rspice_veriloga::Lexer::new(source, source_id)
        .collect_tokens()
        .map(|_| ())
        .map_err(|error| {
            messages.format(
                MessageId::SourceFormatStopped,
                &[("file", logical_path), ("error", &error.to_string())],
            )
        })
}

/// Why Rename refuses a change of more than [`MAX_RENAME_EDITS`] places.
fn too_many_edits(messages: MessageCatalog) -> String {
    messages.format(
        MessageId::SourceRenameTooManyEdits,
        &[("limit", &MAX_RENAME_EDITS.to_string())],
    )
}

/// The lines whose ends lie inside a string: the blanks before their line
/// breaks are part of it. The source is read by the compiler's own lexer, so
/// an apostrophe in a comment or a based number opens nothing.
fn protected_string_lines(source: &str) -> BTreeSet<usize> {
    let source_id = rspice_veriloga::SourceMap::new().add_source("format", String::new());
    let mut lexer = rspice_veriloga::Lexer::new(source, source_id);
    let mut protected = BTreeSet::new();
    let mut line = 0;
    let mut counted = 0;
    let mut line_of = |byte: usize| {
        line += source[counted..byte].matches('\n').count();
        counted = byte;
        line
    };
    while let Ok(token) = lexer.next_token() {
        if token.kind == rspice_veriloga::TokenKind::Eof {
            break;
        }
        if token.kind == rspice_veriloga::TokenKind::StringLiteral {
            let first = line_of(token.span.start as usize);
            let last = line_of(token.span.end as usize);
            protected.extend(first..last);
        }
    }
    protected
}

fn normalize_source_whitespace(source: &str, protected_lines: &BTreeSet<usize>) -> (String, bool) {
    let preferred_eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut output = String::with_capacity(source.len().saturating_add(preferred_eol.len()));
    let mut removed = false;
    for (line_index, segment) in source.split_inclusive('\n').enumerate() {
        let (body, eol) = segment.strip_suffix("\r\n").map_or_else(
            || {
                segment
                    .strip_suffix('\n')
                    .map_or((segment, ""), |body| (body, "\n"))
            },
            |body| (body, "\r\n"),
        );
        if protected_lines.contains(&line_index) {
            output.push_str(body);
        } else {
            let trimmed = body.trim_end_matches([' ', '\t']);
            removed |= trimmed.len() != body.len();
            output.push_str(trimmed);
        }
        output.push_str(eol);
    }
    if source.is_empty() {
        return (source.to_owned(), false);
    }
    if !source.ends_with('\n') {
        output.push_str(preferred_eol);
    }
    (output, removed)
}

pub(super) fn bundle_documents(bundle: &ProjectSourceBundle) -> impl Iterator<Item = (&str, &str)> {
    std::iter::once((bundle.root().logical_path(), bundle.root().content())).chain(
        bundle
            .files()
            .iter()
            .map(|file| (file.logical_path(), file.content())),
    )
}

/// The names of a Verilog-A source, read through the compiler's own lexer.
///
/// A number such as `10p`, `1e-3` or the `10ns` of a time scale, a based
/// number such as `4'b1010` and a string each hold no name, so neither a
/// rename nor a reference search reaches into one, and the code after a based
/// number is read as code. Inside every other token a name is a word as the
/// editor reads words, so `$temperature` and a macro's `` `NAME `` index their
/// word. A stretch the lexer refuses, as a half-typed source holds, is stepped
/// over and lexing resumes after it, so the names on either side stay indexed.
fn lex_veriloga_identifiers(logical_path: &str, source: &str) -> Vec<IndexedToken> {
    use rspice_veriloga::TokenKind;

    let mut source_map = rspice_veriloga::SourceMap::new();
    let source_id = source_map.add_source_mut(logical_path, source);
    let line_starts = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(index, _)| index + 1))
        .collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut resume = 0;
    // Where the number just read ends: a word that starts right there is the
    // rest of its text, as `s` is of `10ns`, and no name.
    let mut number_end = None;
    while resume < source.len() {
        let mut lexer = rspice_veriloga::Lexer::new(&source[resume..], source_id);
        let refused = loop {
            let token = match lexer.next_token() {
                Ok(token) if token.kind == TokenKind::Eof => break None,
                Ok(token) => token,
                Err(error) => break Some(error.span),
            };
            let start = resume + token.span.start as usize;
            let glued = number_end.take() == Some(start);
            let end = match token.kind {
                TokenKind::IntegerLiteral | TokenKind::RealLiteral => {
                    number_end = Some(resume + token.span.end as usize);
                    continue;
                }
                TokenKind::FourStateLiteral | TokenKind::StringLiteral => continue,
                TokenKind::Identifier if glued => continue,
                // A directive's span runs on over the operand its line gives
                // it, whose own tokens the lexer still yields after it.
                TokenKind::Directive => start + token.text.as_deref().map_or(0, str::len),
                _ => resume + token.span.end as usize,
            };
            push_identifier_words(&mut tokens, logical_path, source, &line_starts, start..end);
        };
        let Some(span) = refused else {
            break;
        };
        let start = resume + span.start as usize;
        let end = resume + span.end as usize;
        resume = if end > start {
            end
        } else {
            start + source[start..].chars().next().map_or(1, char::len_utf8)
        };
    }
    tokens
}

/// Index each word of `source[range]`: a letter or `_`, then letters, digits
/// and `_`, the shape every syntax's names take here.
fn push_identifier_words(
    tokens: &mut Vec<IndexedToken>,
    logical_path: &str,
    source: &str,
    line_starts: &[usize],
    range: Range<usize>,
) {
    let mut characters = source[range.clone()].char_indices().peekable();
    while let Some((offset, character)) = characters.next() {
        if !(character == '_' || character.is_alphabetic()) {
            continue;
        }
        let mut word_end = offset + character.len_utf8();
        while let Some(&(next_offset, next)) = characters.peek() {
            if !(next == '_' || next.is_alphanumeric()) {
                break;
            }
            word_end = next_offset + next.len_utf8();
            characters.next();
        }
        let start = range.start + offset;
        let end = range.start + word_end;
        let line = line_starts.partition_point(|&line_start| line_start <= start);
        tokens.push(IndexedToken {
            name: source[start..end].to_owned(),
            logical_path: logical_path.to_owned(),
            byte_range: start..end,
            line,
            column: source[line_starts[line - 1]..start].chars().count() + 1,
            definition: false,
            renamable: false,
        });
    }
}

fn verilog_definitions(
    logical_path: &str,
    source: &str,
    tokens: &[IndexedToken],
) -> Vec<SourceSymbol> {
    let declarations = [
        ("module", SourceSymbolKind::Module),
        ("function", SourceSymbolKind::Function),
        ("parameter", SourceSymbolKind::Parameter),
        ("localparam", SourceSymbolKind::Parameter),
        ("aliasparam", SourceSymbolKind::Parameter),
        ("input", SourceSymbolKind::Port),
        ("output", SourceSymbolKind::Port),
        ("inout", SourceSymbolKind::Port),
        ("electrical", SourceSymbolKind::Net),
        ("discipline", SourceSymbolKind::Discipline),
        ("nature", SourceSymbolKind::Nature),
    ];
    let mut symbols = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let Some((_, kind)) = declarations
            .iter()
            .find(|(keyword, _)| token.name.eq_ignore_ascii_case(keyword))
        else {
            continue;
        };
        let following = &tokens[index + 1..];
        let Some(first) = following
            .iter()
            .take_while(|candidate| candidate.line <= token.line + 8)
            .position(|candidate| !verilog_type_keyword(&candidate.name))
        else {
            continue;
        };
        symbols.push(symbol_from_token(
            logical_path,
            source,
            &following[first],
            *kind,
        ));
        // `input a, b;` and `electrical a, b;` declare every name they list.
        if matches!(kind, SourceSymbolKind::Port | SourceSymbolKind::Net) {
            for pair in following[first..].windows(2) {
                if source[pair[0].byte_range.end..pair[1].byte_range.start].trim() != "," {
                    break;
                }
                symbols.push(symbol_from_token(logical_path, source, &pair[1], *kind));
            }
        }
    }
    deduplicate_symbols(symbols)
}

fn verilog_type_keyword(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "real" | "integer" | "string" | "wire" | "electrical" | "input" | "output" | "inout"
    )
}

fn symbol_from_token(
    logical_path: &str,
    source: &str,
    token: &IndexedToken,
    kind: SourceSymbolKind,
) -> SourceSymbol {
    SourceSymbol {
        name: token.name.clone(),
        kind,
        logical_path: logical_path.to_owned(),
        byte_range: token.byte_range.clone(),
        line: token.line,
        column: token.column,
        signature: source_line_preview(source, token.line),
    }
}

fn deduplicate_symbols(symbols: Vec<SourceSymbol>) -> Vec<SourceSymbol> {
    let mut seen = BTreeSet::new();
    symbols
        .into_iter()
        .filter(|symbol| {
            seen.insert((
                symbol.logical_path.clone(),
                symbol.byte_range.start,
                symbol.byte_range.end,
                symbol.kind,
            ))
        })
        .collect()
}

fn valid_identifier(value: &str) -> bool {
    let mut characters = value.chars();
    characters
        .next()
        .is_some_and(|character| character == '_' || character.is_alphabetic())
        && characters.all(|character| character == '_' || character.is_alphanumeric())
}

fn language_keyword(value: &str) -> bool {
    matches!(
        value,
        "module"
            | "endmodule"
            | "analog"
            | "parameter"
            | "real"
            | "integer"
            | "input"
            | "output"
            | "inout"
            | "electrical"
            | "begin"
            | "end"
    )
}

fn char_to_byte(source: &str, char_index: usize) -> usize {
    source
        .char_indices()
        .nth(char_index)
        .map_or(source.len(), |(byte, _)| byte)
}

pub(super) fn source_line_preview(source: &str, one_based_line: usize) -> String {
    source
        .lines()
        .nth(one_based_line.saturating_sub(1))
        .unwrap_or_default()
        .trim()
        .chars()
        .take(240)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn english() -> MessageCatalog {
        MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates)
    }
    use crate::state::{ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner};

    fn bundle(root_path: &str, root: &str, files: Vec<ProjectSourceFile>) -> ProjectSourceBundle {
        let dependencies = files
            .iter()
            .map(|file| ProjectSourceDependency::try_new(root_path, file.logical_path()).unwrap())
            .collect::<Vec<_>>();
        ProjectSourceBundle::try_new(
            ProjectSourceOwner::ProjectWide,
            root_path,
            root,
            files,
            dependencies,
        )
        .unwrap()
    }

    #[test]
    fn verilog_index_navigates_and_renames_without_touching_comments_or_strings() {
        let bundle = bundle(
            "models/resistor.va",
            "module resistor(p, n);\nparameter real resistance = 1k;\nanalog V(p,n) <+ resistance;\n// resistance stays\nendmodule\n",
            vec![
                ProjectSourceFile::try_new(
                    "models/helper.va",
                    "module helper;\nstring label = \"resistance\";\nreal copy;\nanalog copy = resistance;\nendmodule\n",
                )
                .unwrap(),
            ],
        );
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        assert_eq!(index.definitions("resistance").len(), 1);
        assert_eq!(index.references("resistance").len(), 3);
        // What the rename form states: three occurrences in the two files.
        let caret = "module resistor(p, n);\nparameter real ".chars().count();
        assert_eq!(
            index.rename_extent_at("models/resistor.va", caret, "resistance"),
            (3, 2)
        );
        let changed = index
            .rename_preview_at(
                english(),
                "models/resistor.va",
                caret,
                "resistance",
                "r_value",
            )
            .unwrap();
        assert_eq!(changed.len(), 2);
        let root = changed
            .iter()
            .find(|(path, _)| path == "models/resistor.va")
            .unwrap();
        assert!(root.1.contains("parameter real r_value"));
        assert!(root.1.contains("// resistance stays"));
        let helper = changed
            .iter()
            .find(|(path, _)| path == "models/helper.va")
            .unwrap();
        assert!(helper.1.contains("\"resistance\""));
        assert!(helper.1.contains("copy = r_value"));
    }

    /// A parameter named like a scale factor or an exponent shares its letter
    /// with number literals; renaming it rewrote `10p` and `1e-3` as well, and
    /// a time scale's `1ns` read as a name.
    #[test]
    fn renaming_a_verilog_a_name_leaves_number_literals_alone() {
        let bundle = bundle(
            "models/leaky_cap.va",
            "`timescale 1ns/1ps\nmodule leaky_cap(a, b);\ninout a, b;\nelectrical a, b;\nparameter real p = 10p;\nparameter real e = 2.5e-3;\nanalog I(a, b) <+ p * ddt(V(a, b)) + e * 1e-3 * V(a, b);\nendmodule\n",
            vec![],
        );
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        assert_eq!(index.references("p").len(), 2);
        assert_eq!(index.references("e").len(), 2);
        assert!(index.references("ns").is_empty());
        assert!(index.references("s").is_empty());

        let changed = index.rename_preview(english(), "p", "capacitance").unwrap();
        assert_eq!(changed.len(), 1);
        assert!(changed[0].1.contains("parameter real capacitance = 10p;"));
        assert!(changed[0].1.contains("<+ capacitance * ddt"));

        let changed = index.rename_preview(english(), "e", "leakage").unwrap();
        assert!(changed[0].1.contains("parameter real leakage = 2.5e-3;"));
        assert!(changed[0].1.contains("+ leakage * 1e-3 *"));
    }

    /// A based number's apostrophe once opened a quoted span that ran to the
    /// next apostrophe, hiding every name after it from references.
    #[test]
    fn names_after_a_based_verilog_a_number_are_indexed() {
        let bundle = bundle(
            "models/masked_gain.va",
            "module masked_gain(out);\noutput out;\nelectrical out;\nparameter integer mask = 4'b1010;\nparameter real gain = 2.0;\nanalog V(out) <+ gain * mask;\nendmodule\n",
            vec![],
        );
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        assert_eq!(index.definitions("gain").len(), 1);
        assert_eq!(index.references("gain").len(), 2);
        assert_eq!(index.references("mask").len(), 2);
        let changed = index.rename_preview(english(), "gain", "scale").unwrap();
        assert!(changed[0].1.contains("<+ scale * mask;"));
    }

    /// A source the lexer refuses somewhere, as one being typed is, keeps the
    /// names before and after the refused stretch.
    #[test]
    fn a_verilog_a_stretch_the_lexer_refuses_hides_no_names_around_it() {
        let bundle = bundle(
            "models/half_typed.va",
            "module half_typed(a);\ninout a;\nelectrical a;\nparameter real before = 1.0;\nreal broken = 3e+;\nparameter real after = 2.0;\nanalog V(a) <+ before + after * \"unterminated",
            vec![],
        );
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        assert_eq!(index.definitions("before").len(), 1);
        assert_eq!(index.definitions("after").len(), 1);
        assert_eq!(index.references("before").len(), 2);
        assert_eq!(index.references("after").len(), 2);
        assert!(index.references("unterminated").is_empty());
    }

    /// A string continued onto the next line with `\` was counted as one line,
    /// so every name after it was placed a line early.
    #[test]
    fn verilog_a_names_after_a_continued_string_keep_their_lines() {
        let bundle = bundle(
            "models/continued.va",
            "module continued(a);\ninout a;\nelectrical a;\n`define WARN $strobe(\"first \\\nsecond\")\nparameter real gain = 1.0;\nanalog V(a) <+ gain;\nendmodule\n",
            vec![],
        );
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        let definitions = index.definitions("gain");
        assert_eq!(definitions.len(), 1);
        assert_eq!((definitions[0].line, definitions[0].column), (6, 16));
    }

    const TWO_SCOPES: &str = "`include \"disciplines.vams\"\nmodule one(a, b);\n  inout a, b;\n  electrical a, b;\n  analog V(a, b) <+ 0;\nendmodule\nmodule two(b, c);\n  inout b, c;\n  electrical b, c;\n  real x;\n  analog begin\n    x = V(b, c);\n    I(b, c) <+ x;\n  end\nendmodule\n";

    fn two_scopes() -> LanguageServiceIndex {
        let bundle = bundle("two.va", TWO_SCOPES, Vec::new());
        LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap()
    }

    fn char_of(source: &str, written: &str) -> usize {
        source[..source.find(written).expect("the text is in the source")]
            .chars()
            .count()
    }

    /// Renaming `b` in `electrical a, b;` of the first module rewrites that
    /// module's `b` and leaves the second module's alone, where the rename
    /// used to be refused as ambiguous, or to rewrite every `b` of the file.
    #[test]
    fn a_verilog_a_rename_touches_only_the_scope_of_the_name_under_the_caret() {
        let index = two_scopes();
        let caret = char_of(TWO_SCOPES, "b;\n  analog V(a");
        let changed = index
            .rename_preview_at(english(), "two.va", caret, "b", "bottom")
            .unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(
            changed[0].1,
            TWO_SCOPES
                .replace("module one(a, b);", "module one(a, bottom);")
                .replace("inout a, b;", "inout a, bottom;")
                .replace("electrical a, b;", "electrical a, bottom;")
                .replace("V(a, b)", "V(a, bottom)")
        );
        assert_eq!(index.rename_extent_at("two.va", caret, "b"), (4, 1));
        assert_eq!(index.references_at("two.va", caret, "b").len(), 4);
        // The second declarator of a list is a declaration of its own.
        let index = two_scopes();
        let definition = index.definition_at("two.va", caret, "b").unwrap();
        assert_eq!(definition.line, 2);
        assert_eq!(definition.column, 15);
    }

    /// The Rename form lists each line a rename changes, before and after,
    /// worked out once for each new name; it worked the whole rename out
    /// again on every frame and showed only a count.
    #[test]
    fn a_rename_plan_lists_each_changed_line_and_is_worked_out_once_for_each_name() {
        use crate::workbench::documents::netlist_document::references::RenameRow;
        let caret = char_of(TWO_SCOPES, "b;\n  analog V(a");
        let mut tools = SourceLanguageToolsState {
            index: two_scopes(),
            active_path: "two.va".to_owned(),
            caret,
            query: "b".to_owned(),
            replacement: " bottom ".to_owned(),
            error: None,
            planned: None,
            digest_matches: None,
        };
        let row = |line: usize, before: &str, after: &str| RenameRow {
            file: "two.va".to_owned(),
            line,
            before: before.to_owned(),
            after: after.to_owned(),
        };
        let plan = tools.plan(english()).clone().unwrap();
        assert_eq!(
            plan.rows,
            vec![
                row(2, "module one(a, b);", "module one(a, bottom);"),
                row(3, "inout a, b;", "inout a, bottom;"),
                row(4, "electrical a, b;", "electrical a, bottom;"),
                row(5, "analog V(a, b) <+ 0;", "analog V(a, bottom) <+ 0;"),
            ]
        );
        assert_eq!((plan.places, plan.files), (4, 1));

        // The same name, however spaced, reads the plan already worked out.
        tools.planned = Some(("bottom".to_owned(), Err("worked out".to_owned())));
        tools.replacement = "bottom".to_owned();
        assert_eq!(tools.plan(english()), &Err("worked out".to_owned()));
        // Another name is worked out afresh.
        tools.replacement = "base".to_owned();
        assert_eq!(
            tools.plan(english()).as_ref().map(|plan| plan.rows.len()),
            Ok(4)
        );
        tools.replacement = "begin".to_owned();
        assert!(tools.plan(english()).is_err(), "a reserved word is refused");
    }

    /// The whole reserved-word list and the language's own names are
    /// refused, not the twelve words the guard used to know.
    #[test]
    fn a_verilog_a_rename_to_a_keyword_or_a_built_in_is_refused_in_plain_words() {
        let index = two_scopes();
        let caret = char_of(TWO_SCOPES, "b;\n  analog V(a");
        let refusal = |replacement: &str| {
            index
                .rename_preview_at(english(), "two.va", caret, "b", replacement)
                .unwrap_err()
        };
        assert_eq!(
            refusal("begin"),
            "'begin' is a reserved word of Verilog-A, so it cannot be a name."
        );
        assert_eq!(
            refusal("localparam"),
            "'localparam' is a reserved word of Verilog-A, so it cannot be a name."
        );
        assert_eq!(
            refusal("ddt"),
            "'ddt' already means something in Verilog-A, so it cannot be a name."
        );
        assert_eq!(refusal("$strobe"), "'$strobe' is not a valid name.");
        assert_eq!(refusal("2b"), "'2b' is not a valid name.");
    }

    #[test]
    fn a_verilog_a_rename_that_would_change_the_meaning_is_refused() {
        let source = "module m(p);\n  inout p;\n  electrical p;\n  real a, b;\n  analog function real f;\n    input c;\n    real d;\n    f = a + c + b;\n  endfunction\n  analog begin : body\n    integer k;\n    k = 1;\n    V(p) <+ a * k;\n  end\nendmodule\n";
        let bundle = bundle("m.va", source, Vec::new());
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        let rename = |written: &str, name: &str, replacement: &str| {
            index.rename_preview_at(
                english(),
                "m.va",
                char_of(source, written),
                name,
                replacement,
            )
        };
        assert_eq!(
            rename("a, b;", "a", "b").unwrap_err(),
            "'b' is already declared beside 'a'."
        );
        assert_eq!(
            rename("a, b;", "a", "d").unwrap_err(),
            "'d' is declared in an inner scope that uses 'a' at line 8, and would hide it there."
        );
        assert_eq!(
            rename("c;\n", "c", "a").unwrap_err(),
            "Line 8 already uses 'a', which would then mean the renamed 'c'."
        );
        // Fine: nothing inside `body` is called `q`, and `k` is local to it.
        let renamed = rename("k;\n", "k", "q").unwrap();
        assert_eq!(
            renamed[0].1,
            source
                .replace("integer k;", "integer q;")
                .replace("k = 1;", "q = 1;")
                .replace("a * k;", "a * q;")
        );
    }

    /// A file that does not read has no scopes to rename within.
    #[test]
    fn a_verilog_a_rename_in_a_module_that_does_not_read_says_which_line() {
        let source = "module m(p);\n  inout p;\n  electrical p;\n  parameter real g = ;\n  analog V(p) <+ g;\nendmodule\n";
        let bundle = bundle("m.va", source, Vec::new());
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        let refusal = index
            .rename_preview_at(english(), "m.va", char_of(source, "g = ;"), "g", "gain")
            .unwrap_err();
        assert!(
            refusal.starts_with("Rename needs to read the whole file, and line 4"),
            "{refusal}"
        );
    }

    /// A parameter connected by name from an instance cannot be followed.
    #[test]
    fn a_port_or_parameter_connected_by_name_is_not_renamed_behind_it() {
        let source = "module inner(p);\n  inout p;\n  electrical p;\n  parameter real g = 1;\n  analog V(p) <+ g;\nendmodule\nmodule outer(q);\n  inout q;\n  electrical q;\n  inner #(.g(2)) u1 (.p(q));\nendmodule\n";
        let bundle = bundle("m.va", source, Vec::new());
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        let refusal = index
            .rename_preview_at(english(), "m.va", char_of(source, "g = 1"), "g", "gain")
            .unwrap_err();
        assert_eq!(
            refusal,
            "'g' is connected by name at m.va:10, which Rename cannot follow."
        );
    }

    /// References list the uses of the one declaration, with their columns.
    #[test]
    fn verilog_a_references_are_those_of_the_declaration_under_the_caret() {
        let index = two_scopes();
        let caret = char_of(TWO_SCOPES, "x = V(");
        let references = index.references_at("two.va", caret, "x");
        assert_eq!(
            references
                .iter()
                .map(|reference| (
                    reference.line,
                    reference.column,
                    reference.line_preview.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                (10, 8, "real x;"),
                (12, 5, "x = V(b, c);"),
                (13, 16, "I(b, c) <+ x;"),
            ]
        );
    }

    #[test]
    fn language_index_uses_unicode_project_path_identity() {
        let source = "module mesurer;\nendmodule\n";
        let bundle = bundle("Flux/été.va", source, Vec::new());
        let index = LanguageServiceIndex::build(ProjectId::new(), &bundle).unwrap();
        let alias = "FLUX/ÉTÉ.VA";

        assert_eq!(index.document_symbols(alias).len(), 1);
        assert_eq!(index.symbol_at(alias, 7), Some("mesurer"));
        assert_eq!(index.references("mesurer").len(), 1);
        assert_eq!(index.rename_extent("mesurer"), (1, 1));
    }
}
