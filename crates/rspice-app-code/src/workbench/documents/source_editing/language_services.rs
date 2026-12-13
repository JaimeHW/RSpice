//! Go to definition, Find references and Rename over a project's Verilog-A
//! source, bound to one revision of it.
//!
//! Every answer comes from the editor's reading of the source
//! ([`VerilogAReading`]): the compile's own preprocessor, lexer and parser,
//! so a name a macro use declares, a name an include declares, and a macro
//! itself are all found where the user wrote them, and a rename reaches
//! exactly the uses of the declaration under the caret, in every file, and
//! inside the macro bodies that write it. Comments, strings and lines a
//! conditional leaves out are never edited.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use rspice_veriloga::source_reading::{SourceReading, SymbolKind};

use super::SourceEditingParts;
use super::veriloga_reading::VerilogAReading;
use crate::product::{ContentDigest, ProjectId};
use crate::state::{ProjectSourceBundle, ProjectSourceId};
use crate::workbench::{MessageCatalog, MessageId};

use super::veriloga_catalog::VerilogACatalog;

/// One occurrence of a name, as Find references lists it: where it is, and
/// the line it sits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SymbolOccurrence {
    pub logical_path: String,
    pub line: usize,
    pub column: usize,
    pub line_preview: String,
}

/// The reading of one revision of a bundle the language tools answer from.
#[derive(Debug, Clone)]
pub struct LanguageServiceIndex {
    pub project_id: ProjectId,
    pub bundle_id: ProjectSourceId,
    pub bundle_revision: u64,
    pub closure_digest: ContentDigest,
    reading: Arc<VerilogAReading>,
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
    planned: Option<(String, Result<(), String>)>,
    /// Whether the index's closure digest is the bundle's, taken once: the
    /// index is of one revision, and the bundle at another is never it.
    digest_matches: Option<bool>,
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

    /// Whether renaming to the new name is refused, and why, in the words
    /// of `messages`, the catalogue the form is shown in.
    pub(crate) fn plan(&mut self, messages: MessageCatalog) -> &Result<(), String> {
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
    let index = LanguageServiceIndex::build(
        parts.model.workspace.content.project.id(),
        bundle,
        parts.code.veriloga.reading.as_ref(),
    )
    .ok_or_else(|| messages.text(MessageId::SourceIndexUnavailable))?;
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
    let mut replacements = replacements;
    let binding = if state
        .index
        .names_module_at(&state.active_path, state.caret, &state.query)
    {
        module_follows_rename(parts.model, &state, &mut replacements)?
    } else {
        None
    };
    let changed_files = parts.code.source_edit_history.replace_and_bind(
        parts.model,
        state.index.bundle_id,
        replacements,
        binding,
        messages,
    )?;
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

/// What a rename of a module moves with it: the entry module the bundle's
/// build profile names, written into `replacements`, and the module the
/// view that owns the bundle compiles, returned to move in the same step.
fn module_follows_rename(
    model: &crate::workbench::app_state::Model,
    state: &SourceLanguageToolsState,
    replacements: &mut Vec<(String, String)>,
) -> Result<Option<super::source_edit_history::ModuleBindingEdit>, String> {
    let Some(bundle) = model
        .workspace
        .content
        .project_sources
        .get_bundle(state.index.bundle_id)
    else {
        return Ok(None);
    };
    let (old, new) = (state.query.as_str(), state.new_name());
    if let Ok(resolved) = super::veriloga_profile::resolve_veriloga_build_profile(bundle)
        && let Some(path) = resolved.logical_path
        && resolved
            .profile
            .entry_modules
            .iter()
            .any(|entry| entry == old)
    {
        let mut profile = resolved.profile;
        for entry in &mut profile.entry_modules {
            if entry == old {
                new.clone_into(entry);
            }
        }
        replacements.push((path, profile.to_toml()?));
    }
    let crate::state::ProjectSourceOwner::CellView { reference } = bundle.owner() else {
        return Ok(None);
    };
    let bound = crate::state::workspace::project_veriloga_binding_for_view(
        &model.workspace,
        &model.library_manager,
        reference,
    )
    .ok()
    .filter(|binding| binding.selected_module() == old);
    Ok(
        bound.map(|_| super::source_edit_history::ModuleBindingEdit {
            view: reference.clone(),
            before: super::source_edit_history::bound_module(model, reference).map(str::to_owned),
            after: new.to_owned(),
        }),
    )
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

impl LanguageServiceIndex {
    /// The index of `bundle` as it stands: `reading` when it is of this
    /// revision, else a reading taken now. `None` when the source cannot be
    /// read at all.
    pub(crate) fn build(
        project_id: ProjectId,
        bundle: &ProjectSourceBundle,
        reading: Option<&Arc<VerilogAReading>>,
    ) -> Option<Self> {
        let reading = match reading.filter(|reading| reading.reads(bundle)) {
            Some(reading) => Arc::clone(reading),
            None => Arc::new(VerilogAReading::read_now(bundle)?),
        };
        Some(Self {
            project_id,
            bundle_id: bundle.id(),
            bundle_revision: bundle.revision().get(),
            closure_digest: bundle.closure_digest(),
            reading,
        })
    }

    pub(crate) fn is_current(&self, project_id: ProjectId, bundle: &ProjectSourceBundle) -> bool {
        self.project_id == project_id
            && self.bundle_id == bundle.id()
            && self.bundle_revision == bundle.revision().get()
            && self.closure_digest == bundle.closure_digest()
    }

    fn read(&self) -> &SourceReading {
        self.reading.reading()
    }

    /// The file at `logical_path`, with its text as it was read.
    fn file(&self, logical_path: &str) -> Option<(u32, &str)> {
        let file = self.read().file_index(logical_path)?;
        Some((file, self.reading.text(file)?))
    }

    fn path(&self, file: u32) -> &str {
        self.read()
            .file(file)
            .map_or_else(Default::default, |read| read.path.as_str())
    }

    /// The name, macro or macro definition written at `char_index` of
    /// `logical_path`, or the word there.
    pub(crate) fn symbol_at(&self, logical_path: &str, char_index: usize) -> Option<&str> {
        let (file, text) = self.file(logical_path)?;
        let byte = char_to_byte(text, char_index);
        let read = self.read();
        if let Some((_, written)) = read.name_at(file, byte) {
            return Some(&written.name);
        }
        if let Some((_, used)) = read.macro_use_at(file, byte) {
            return Some(&used.name);
        }
        if let Some((_, defined)) = read.macro_defined_at(file, byte) {
            return Some(&defined.name);
        }
        word_at(text, byte)
    }

    /// What the name `name` written at `char_index` of `logical_path`
    /// refers to.
    fn target(&self, logical_path: &str, char_index: usize, name: &str) -> Option<Target> {
        let (file, text) = self.file(logical_path)?;
        let byte = char_to_byte(text, char_index);
        let read = self.read();
        if let Some((_, written)) = read
            .name_at(file, byte)
            .filter(|(_, written)| written.name == name)
        {
            return written
                .declaration
                .map(|index| Target::Declaration(index as usize));
        }
        if let Some((_, used)) = read
            .macro_use_at(file, byte)
            .filter(|(_, used)| used.name == name)
        {
            return used.definition.map(|index| Target::Macro(index as usize));
        }
        read.macro_defined_at(file, byte)
            .filter(|(_, defined)| defined.name == name)
            .map(|(index, _)| Target::Macro(index))
    }

    /// Where `target`'s name is written in the bundle's own files, by file,
    /// each file's ranges in text order: in its declaration and every use,
    /// in the arguments of the macro uses that pass it, and in the bodies of
    /// the macros that write it.
    fn sites(&self, target: Target) -> BTreeMap<u32, Vec<Range<usize>>> {
        let read = self.read();
        let mut places = BTreeSet::new();
        match target {
            Target::Declaration(index) => {
                for written in read.references(index) {
                    if written.written() {
                        places.insert(key(written.place.file, written.place.range()));
                    } else {
                        places.extend(written.body.iter().map(|body| key(body.file, body.range())));
                    }
                }
            }
            Target::Macro(index) => {
                let Some(definition) = read.macros.get(index) else {
                    return BTreeMap::new();
                };
                places.insert(key(definition.place.file, definition.place.range()));
                for used in &read.macro_uses {
                    if used.definition == Some(index as u32)
                        || (used.by_directive && used.name == definition.name)
                    {
                        let end = used.place.end as usize;
                        places.insert(key(used.place.file, end - used.name.len()..end));
                    }
                }
                // A use another macro's body writes is read only where that
                // macro is used, so it is found in the body's text.
                for other in &read.macros {
                    if let Some(text) = self.reading.text(other.place.file) {
                        let body = definition_text(text, other.place.end as usize);
                        for at in macro_uses_in(text, body, &definition.name) {
                            places.insert(key(other.place.file, at));
                        }
                    }
                }
            }
        }
        let mut sites = BTreeMap::<u32, Vec<Range<usize>>>::new();
        // In order of file and place: each file's ranges in text order.
        for (file, start, end) in places {
            if read.file(file).is_some_and(|read| !read.built_in) {
                sites.entry(file).or_default().push(start..end);
            }
        }
        sites
    }

    /// The uses of `name` that refer to no declaration.
    fn undeclared_uses(&self, name: &str) -> BTreeMap<u32, Vec<Range<usize>>> {
        let mut sites = BTreeMap::<u32, Vec<Range<usize>>>::new();
        for written in self.read().names.iter().filter(|written| {
            written.name == name && written.declaration.is_none() && written.written()
        }) {
            sites
                .entry(written.place.file)
                .or_default()
                .push(written.place.range());
        }
        sites
    }

    /// Where the declaration or definition of the name at `char_index` of
    /// `logical_path` is written.
    pub(crate) fn definition_at(
        &self,
        logical_path: &str,
        char_index: usize,
        name: &str,
    ) -> Option<SymbolPlace> {
        let place = match self.target(logical_path, char_index, name)? {
            Target::Declaration(index) => self.read().declarations.get(index)?.place,
            Target::Macro(index) => self.read().macros.get(index)?.place,
        };
        let file = self.read().file(place.file)?;
        // A built-in header's text is the library's, which the compile read.
        let (text, header) = if file.built_in {
            let (identity, text) = super::builtin_header(&file.path)?;
            (text, Some(identity))
        } else {
            (self.reading.text(place.file)?, None)
        };
        let (line, column) = place_of(text, place.start as usize);
        Some(SymbolPlace {
            logical_path: self.path(place.file).to_owned(),
            line,
            column,
            header,
        })
    }

    /// Every place the name at `char_index` of `logical_path` is written,
    /// in file and text order: the uses of what it refers to, or, for a
    /// name nothing declares, every use of it that nothing declares.
    pub(crate) fn references_at(
        &self,
        logical_path: &str,
        char_index: usize,
        name: &str,
    ) -> Vec<SymbolOccurrence> {
        let sites = match self.target(logical_path, char_index, name) {
            Some(target) => self.sites(target),
            None => self.undeclared_uses(name),
        };
        let mut occurrences = Vec::new();
        for (file, ranges) in sites {
            let text = self.reading.text(file).unwrap_or_default();
            for range in ranges {
                let (line, column) = place_of(text, range.start);
                occurrences.push(SymbolOccurrence {
                    logical_path: self.path(file).to_owned(),
                    line,
                    column,
                    line_preview: source_line_preview(text, line),
                });
            }
        }
        occurrences
    }

    /// What a rename of the name at `char_index` of `logical_path` rewrites:
    /// its uses and the files they sit in.
    /// Whether the name at `char_index` of `logical_path`, read as `name`,
    /// is a module's.
    pub(crate) fn names_module_at(
        &self,
        logical_path: &str,
        char_index: usize,
        name: &str,
    ) -> bool {
        matches!(
            self.target(logical_path, char_index, name),
            Some(Target::Declaration(index))
                if self.read().declarations.get(index).is_some_and(|declaration| {
                    declaration.kind == SymbolKind::Module
                })
        )
    }

    /// What a rename of the name at `char_index` of `logical_path`
    /// rewrites: how many places, in how many files.
    pub fn rename_extent_at(
        &self,
        logical_path: &str,
        char_index: usize,
        name: &str,
    ) -> (usize, usize) {
        self.target(logical_path, char_index, name)
            .map_or((0, 0), |target| {
                let sites = self.sites(target);
                (sites.values().map(Vec::len).sum(), sites.len())
            })
    }

    /// Whether a rename of the name at `char_index` of `logical_path` to
    /// `replacement` is refused, and why.
    pub(crate) fn rename_plan_at(
        &self,
        messages: MessageCatalog,
        logical_path: &str,
        char_index: usize,
        name: &str,
        replacement: &str,
    ) -> Result<(), String> {
        self.rename_preview_at(messages, logical_path, char_index, name, replacement)
            .map(|_| ())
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
        if rspice_veriloga::language_catalog::is_reserved_word(replacement) {
            return Err(refused(MessageId::SourceRenameReservedWord, replacement));
        }
        if !valid_identifier(replacement) {
            return Err(refused(MessageId::SourceRenameNotAName, replacement));
        }
        let catalog = VerilogACatalog::get();
        if catalog.reserves(replacement) {
            return Err(refused(MessageId::SourceRenameBuiltIn, replacement));
        }
        let read = self.read();
        let Some(target) = self.target(logical_path, char_index, name) else {
            if catalog.reserves(name) || rspice_veriloga::language_catalog::is_reserved_word(name) {
                return Err(refused(MessageId::SourceRenamePartOfLanguage, name));
            }
            if let Some(stop) = read
                .file_index(logical_path)
                .and_then(|file| read.stop_in_unit_of(file))
            {
                return Err(self.unreadable(messages, stop));
            }
            return Err(refused(MessageId::SourceNoDefinition, name));
        };
        let declared = match target {
            Target::Declaration(index) => read.declarations.get(index).map(|found| found.place),
            Target::Macro(index) => read.macros.get(index).map(|found| found.place),
        };
        if declared
            .and_then(|place| read.file(place.file))
            .is_none_or(|file| file.built_in)
        {
            return Err(refused(MessageId::SourceRenamePartOfLanguage, name));
        }
        let sites = self.sites(target);
        for file in sites.keys() {
            if let Some(stop) = read.stop_in_unit_of(*file) {
                return Err(self.unreadable(messages, stop));
            }
        }
        match target {
            Target::Declaration(index) => {
                self.declaration_refusal(messages, index, name, replacement)?;
            }
            Target::Macro(index) => self.macro_refusal(messages, index, name, replacement)?,
        }
        let mut replacements = Vec::with_capacity(sites.len());
        for (file, ranges) in sites {
            let mut text = self
                .reading
                .text(file)
                .ok_or_else(|| {
                    messages.format(MessageId::SourceNotInProject, &[("file", self.path(file))])
                })?
                .to_owned();
            for range in ranges.into_iter().rev() {
                text.replace_range(range, replacement);
            }
            replacements.push((self.path(file).to_owned(), text));
        }
        Ok(replacements)
    }

    /// Why a rename is refused in a source that does not read whole:
    /// where the reading stopped, and why.
    fn unreadable(
        &self,
        messages: MessageCatalog,
        stop: &rspice_veriloga::source_reading::ReadingStop,
    ) -> String {
        // A stop the reading could not place is named by its unit's file.
        let file = stop
            .file
            .or_else(|| stop.unit.first().copied())
            .map_or_else(Default::default, |file| self.path(file));
        messages.format(
            if stop.line == 0 {
                MessageId::SourceRenameUnreadableFile
            } else {
                MessageId::SourceRenameUnreadable
            },
            &[
                ("line", &stop.line.to_string()),
                ("reason", &stop.message),
                ("file", file),
            ],
        )
    }

    /// Why renaming declaration `index` to `replacement` would change what
    /// the source means, when it would.
    fn declaration_refusal(
        &self,
        messages: MessageCatalog,
        index: usize,
        name: &str,
        replacement: &str,
    ) -> Result<(), String> {
        let read = self.read();
        let Some(declaration) = read.declarations.get(index) else {
            return Ok(());
        };
        if read.declared_in(declaration.scope, replacement).is_some() {
            return Err(messages.format(
                MessageId::SourceRenameDeclaredBeside,
                &[("new", replacement), ("name", name)],
            ));
        }
        // A use of the name that an inner declaration of the new name would
        // take over.
        for written in read.references(index) {
            let shadowed = read
                .enclosing_scopes(written.at)
                .into_iter()
                .take_while(|scope| *scope != declaration.scope)
                .any(|scope| read.declared_in(scope, replacement).is_some());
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
        for written in read
            .names
            .iter()
            .filter(|written| written.name == replacement)
        {
            let captured = read
                .enclosing_scopes(written.at)
                .into_iter()
                .take_while(|scope| read.declared_in(*scope, replacement).is_none())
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
        if matches!(declaration.kind, SymbolKind::Port | SymbolKind::Parameter)
            && let Some(member) = read.member_named(name)
        {
            return Err(messages.format(
                MessageId::SourceRenameConnectedByName,
                &[
                    ("name", name),
                    ("file", self.path(member.place.file)),
                    ("line", &member.line.to_string()),
                ],
            ));
        }
        Ok(())
    }

    /// Why renaming the macro `index` to `replacement` is refused, when it
    /// is: the source defines its name more than once, or already defines
    /// the new name.
    fn macro_refusal(
        &self,
        messages: MessageCatalog,
        index: usize,
        name: &str,
        replacement: &str,
    ) -> Result<(), String> {
        let read = self.read();
        let definitions = read
            .macros
            .iter()
            .filter(|definition| definition.name == name)
            .count();
        if definitions > 1 {
            return Err(messages.format(
                MessageId::SourceRenameDefinedTwice,
                &[("name", name), ("count", &definitions.to_string())],
            ));
        }
        if read
            .macros
            .iter()
            .any(|definition| definition.name == replacement)
            || read.macro_uses.iter().any(|used| used.name == replacement)
        {
            return Err(messages.format(
                MessageId::SourceRenameDeclaredBeside,
                &[("new", replacement), ("name", name)],
            ));
        }
        let _ = index;
        Ok(())
    }
}

/// A place a definition is written: one-based line and column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SymbolPlace {
    pub logical_path: String,
    pub line: usize,
    pub column: usize,
    /// The canonical identity of the built-in header the definition is
    /// written in, which is read and never edited; `None` in the bundle's
    /// own files.
    pub header: Option<&'static str>,
}

/// What a name under the caret refers to: a declaration or a macro, by its
/// index into the reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Declaration(usize),
    Macro(usize),
}

/// A place as a key that sorts by file, then by place in the file.
fn key(file: u32, range: Range<usize>) -> (u32, usize, usize) {
    (file, range.start, range.end)
}

/// The text of the `` `define `` whose name ends at byte `name_end` of
/// `text`: up to the first line end no backslash continues.
fn definition_text(text: &str, name_end: usize) -> Range<usize> {
    let mut end = name_end.min(text.len());
    while let Some(feed) = text[end..].find('\n') {
        let line_end = end + feed;
        if text[..line_end].trim_end_matches('\r').ends_with('\\') {
            end = line_end + 1;
        } else {
            return name_end..line_end;
        }
    }
    name_end..text.len()
}

/// The ranges of the name in each `` `name `` written in `text[within]`.
fn macro_uses_in(text: &str, within: Range<usize>, name: &str) -> Vec<Range<usize>> {
    let part = &text[within.clone()];
    let written = format!("`{name}");
    part.match_indices(&written)
        .filter(|(at, _)| {
            !part[at + written.len()..]
                .chars()
                .next()
                .is_some_and(|next| next == '_' || next == '$' || next.is_alphanumeric())
        })
        .map(|(at, _)| {
            let start = within.start + at + 1;
            start..start + name.len()
        })
        .collect()
}

/// The word around byte `offset` of `text`.
fn word_at(text: &str, offset: usize) -> Option<&str> {
    let word = |character: char| character == '_' || character.is_alphanumeric();
    let offset = offset.min(text.len());
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, character)| word(*character))
        .last()
        .map_or(offset, |(at, _)| at);
    let end = text[offset..]
        .char_indices()
        .find(|(_, character)| !word(*character))
        .map_or(text.len(), |(at, _)| offset + at);
    (end > start).then(|| &text[start..end])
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

/// Whether `value` is a name the compiler's lexer reads as one: a single
/// identifier, keywords excluded.
fn valid_identifier(value: &str) -> bool {
    let source = rspice_veriloga::SourceMap::new().add_source("name", String::new());
    rspice_veriloga::Lexer::new(value, source)
        .collect_tokens()
        .is_ok_and(|tokens| {
            matches!(
                tokens.as_slice(),
                [token, end] if token.kind == rspice_veriloga::TokenKind::Identifier
                    && token.span.start == 0
                    && token.span.end as usize == value.len()
                    && end.kind == rspice_veriloga::TokenKind::Eof
            )
        })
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

    fn index_of(bundle: &ProjectSourceBundle) -> LanguageServiceIndex {
        LanguageServiceIndex::build(ProjectId::new(), bundle, None).expect("the source reads")
    }

    fn char_of(source: &str, written: &str) -> usize {
        source[..source.find(written).expect("the text is in the source")]
            .chars()
            .count()
    }

    #[test]
    fn verilog_index_navigates_and_renames_without_touching_comments_or_strings() {
        let root = "`include \"disciplines.vams\"\nmodule resistor(p, n);\ninout p, n;\nelectrical p, n;\nparameter real resistance = 1k;\n`include \"helper.vams\"\nanalog V(p,n) <+ resistance;\n// resistance stays\nendmodule\n";
        let bundle = bundle(
            "models/resistor.va",
            root,
            vec![
                ProjectSourceFile::try_new(
                    "models/helper.vams",
                    "real copy;\nanalog initial begin\n  copy = resistance;\n  $strobe(\"resistance\");\nend\n",
                )
                .unwrap(),
            ],
        );
        let index = index_of(&bundle);
        let caret = char_of(root, "resistance = 1k");
        // The declaration, its use in the root and its use in the fragment
        // the root includes.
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
            .find(|(path, _)| path == "models/helper.vams")
            .unwrap();
        assert!(helper.1.contains("\"resistance\""));
        assert!(helper.1.contains("copy = r_value"));
    }

    /// A parameter named like a scale factor or an exponent shares its letter
    /// with number literals; renaming it rewrote `10p` and `1e-3` as well.
    #[test]
    fn renaming_a_verilog_a_name_leaves_number_literals_alone() {
        let source = "`include \"disciplines.vams\"\n`timescale 1ns/1ps\nmodule leaky_cap(a, b);\ninout a, b;\nelectrical a, b;\nparameter real p = 10p;\nparameter real e = 2.5e-3;\nanalog I(a, b) <+ p * ddt(V(a, b)) + e * 1e-3 * V(a, b);\nendmodule\n";
        let bundle = bundle("models/leaky_cap.va", source, vec![]);
        let index = index_of(&bundle);
        let path = "models/leaky_cap.va";
        let changed = index
            .rename_preview_at(
                english(),
                path,
                char_of(source, "p = 10p"),
                "p",
                "capacitance",
            )
            .unwrap();
        assert!(changed[0].1.contains("parameter real capacitance = 10p;"));
        assert!(changed[0].1.contains("<+ capacitance * ddt"));
        let changed = index
            .rename_preview_at(english(), path, char_of(source, "e = 2.5"), "e", "leakage")
            .unwrap();
        assert!(changed[0].1.contains("parameter real leakage = 2.5e-3;"));
        assert!(changed[0].1.contains("+ leakage * 1e-3 *"));
    }

    /// A parameter a macro use declares, as every CMC model declares its
    /// parameters, is found and renamed where the user wrote it: in the
    /// macro use's arguments.
    #[test]
    fn a_name_a_macro_use_declares_is_renamed_in_its_arguments() {
        let source = "`include \"disciplines.vams\"\n`define MPRoo(nam, def, uni, des) (* units=uni, desc=des *) parameter real nam = def;\nmodule m(p);\ninout p;\nelectrical p;\n`MPRoo( gain ,1.0 ,\"\" ,\"Gain\" )\nanalog V(p) <+ gain;\nendmodule\n";
        let bundle = bundle("m.va", source, vec![]);
        let index = index_of(&bundle);
        let caret = char_of(source, "gain;");
        let definition = index.definition_at("m.va", caret, "gain").unwrap();
        assert_eq!((definition.line, definition.column), (6, 9));
        let changed = index
            .rename_preview_at(english(), "m.va", caret, "gain", "scale")
            .unwrap();
        assert_eq!(
            changed[0].1,
            source
                .replace("( gain ,", "( scale ,")
                .replace("<+ gain;", "<+ scale;")
        );
    }

    /// A macro is a symbol: go to definition reaches its `` `define ``, and
    /// a rename rewrites the definition, every use and every conditional
    /// that names it.
    #[test]
    fn a_macro_is_found_and_renamed_with_its_uses() {
        let source = "`include \"disciplines.vams\"\n`define GAIN 2.0\n`define TWICE (`GAIN * 2)\nmodule m(p);\ninout p;\nelectrical p;\n`ifdef GAIN\nanalog V(p) <+ `GAIN + `TWICE;\n`endif\nendmodule\n";
        let bundle = bundle("m.va", source, vec![]);
        let index = index_of(&bundle);
        let caret = char_of(source, "GAIN + ");
        let definition = index.definition_at("m.va", caret, "GAIN").unwrap();
        assert_eq!((definition.line, definition.column), (2, 9));
        let changed = index
            .rename_preview_at(english(), "m.va", caret, "GAIN", "SCALE")
            .unwrap();
        assert_eq!(changed[0].1, source.replace("GAIN", "SCALE"));
        assert_eq!(index.references_at("m.va", caret, "GAIN").len(), 4);
    }

    /// A macro a built-in header defines is found at its `` `define `` in
    /// that header, which is named so it can be opened read-only.
    #[test]
    fn a_macro_a_built_in_header_defines_is_found_in_the_header() {
        let source = "`include \"disciplines.vams\"\n`include \"constants.vams\"\nmodule m(p);\ninout p;\nelectrical p;\nanalog V(p) <+ `M_TWO_PI;\nendmodule\n";
        let bundle = bundle("m.va", source, vec![]);
        let index = index_of(&bundle);
        let definition = index
            .definition_at("m.va", char_of(source, "M_TWO_PI;"), "M_TWO_PI")
            .expect("the header defines it");
        let (identity, header) =
            crate::workbench::documents::source_editing::builtin_header("constants.vams")
                .expect("the header");
        let line = header
            .lines()
            .position(|line| line.starts_with("`define M_TWO_PI"))
            .expect("its define")
            + 1;
        assert_eq!(definition.header, Some(identity));
        assert_eq!((definition.line, definition.column), (line, 9));
    }

    /// A name a macro's body writes is renamed in the body, where a rename
    /// used to leave it behind.
    #[test]
    fn a_name_a_macro_body_writes_is_renamed_in_the_body() {
        let source = "`include \"disciplines.vams\"\n`define VTH_EFF (vth0 + dv)\nmodule m(p);\ninout p;\nelectrical p;\nparameter real vth0 = 0.4;\nparameter real dv = 0.1;\nanalog V(p) <+ `VTH_EFF;\nendmodule\n";
        let bundle = bundle("m.va", source, vec![]);
        let index = index_of(&bundle);
        let changed = index
            .rename_preview_at(
                english(),
                "m.va",
                char_of(source, "vth0 = 0.4"),
                "vth0",
                "vt",
            )
            .unwrap();
        assert_eq!(changed[0].1, source.replace("vth0", "vt"));
    }

    const TWO_SCOPES: &str = "`include \"disciplines.vams\"\nmodule one(a, b);\n  inout a, b;\n  electrical a, b;\n  analog V(a, b) <+ 0;\nendmodule\nmodule two(b, c);\n  inout b, c;\n  electrical b, c;\n  real x;\n  analog begin\n    x = V(b, c);\n    I(b, c) <+ x;\n  end\nendmodule\n";

    fn two_scopes() -> LanguageServiceIndex {
        index_of(&bundle("two.va", TWO_SCOPES, Vec::new()))
    }

    /// Renaming `b` in `electrical a, b;` of the first module rewrites that
    /// module's `b` and leaves the second module's alone.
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
        let definition = index.definition_at("two.va", caret, "b").unwrap();
        assert_eq!((definition.line, definition.column), (2, 15));
    }

    /// The Rename form works a rename out once for each new name.
    #[test]
    fn a_rename_plan_is_worked_out_once_for_each_name() {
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
        assert_eq!(tools.plan(english()), &Ok(()));
        tools.planned = Some(("bottom".to_owned(), Err("worked out".to_owned())));
        tools.replacement = "bottom".to_owned();
        assert_eq!(tools.plan(english()), &Err("worked out".to_owned()));
        tools.replacement = "base".to_owned();
        assert_eq!(tools.plan(english()), &Ok(()));
        tools.replacement = "begin".to_owned();
        assert!(tools.plan(english()).is_err(), "a reserved word is refused");
    }

    /// The compiler's own words are refused, and a name is what its lexer
    /// reads as one.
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
            "'begin' is a keyword of Verilog-A, so Rename does not use it as a name."
        );
        assert!(refusal("localparam").starts_with("'localparam' is a keyword"));
        assert!(refusal("current").starts_with("'current' is a keyword"));
        assert_eq!(
            refusal("ddt"),
            "'ddt' already means something in Verilog-A, so Rename does not use it as a name."
        );
        assert_eq!(refusal("$strobe"), "'$strobe' is not a valid name.");
        assert_eq!(refusal("2b"), "'2b' is not a valid name.");
        assert_eq!(refusal("größe"), "'größe' is not a valid name.");
    }

    #[test]
    fn a_verilog_a_rename_that_would_change_the_meaning_is_refused() {
        let source = "`include \"disciplines.vams\"\nmodule m(p);\n  inout p;\n  electrical p;\n  real a, b;\n  analog function real f;\n    input c;\n    real d;\n    f = a + c + b;\n  endfunction\n  analog begin : body\n    integer k;\n    k = 1;\n    V(p) <+ a * k;\n  end\nendmodule\n";
        let bundle = bundle("m.va", source, Vec::new());
        let index = index_of(&bundle);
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
            "'d' is declared in an inner scope that uses 'a' at line 9, and would hide it there."
        );
        assert_eq!(
            rename("c;\n", "c", "a").unwrap_err(),
            "Line 9 already uses 'a', which would then mean the renamed 'c'."
        );
        let renamed = rename("k;\n", "k", "q").unwrap();
        assert_eq!(
            renamed[0].1,
            source
                .replace("integer k;", "integer q;")
                .replace("k = 1;", "q = 1;")
                .replace("a * k;", "a * q;")
        );
    }

    /// A source with a line that does not read is not renamed in: the
    /// names on that line are not known.
    #[test]
    fn a_verilog_a_rename_in_a_module_that_does_not_read_says_which_line() {
        let source = "`include \"disciplines.vams\"\nmodule m(p);\n  inout p;\n  electrical p;\n  parameter real g = 1;\n  real h = ;\n  analog V(p) <+ g;\nendmodule\n";
        let bundle = bundle("m.va", source, Vec::new());
        let index = index_of(&bundle);
        let refusal = index
            .rename_preview_at(english(), "m.va", char_of(source, "g = 1"), "g", "gain")
            .unwrap_err();
        assert!(refusal.contains("line 6"), "{refusal}");
    }

    /// A parameter connected by name from an instance cannot be followed.
    #[test]
    fn a_port_or_parameter_connected_by_name_is_not_renamed_behind_it() {
        let source = "`include \"disciplines.vams\"\nmodule inner(p);\n  inout p;\n  electrical p;\n  parameter real g = 1;\n  analog V(p) <+ g;\nendmodule\nmodule outer(q);\n  inout q;\n  electrical q;\n  inner #(.g(2)) u1 (.p(q));\nendmodule\n";
        let bundle = bundle("m.va", source, Vec::new());
        let index = index_of(&bundle);
        let refusal = index
            .rename_preview_at(english(), "m.va", char_of(source, "g = 1"), "g", "gain")
            .unwrap_err();
        assert_eq!(
            refusal,
            "'g' is connected by name at m.va:11, which Rename cannot follow."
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
        let index = index_of(&bundle);
        let alias = "FLUX/ÉTÉ.VA";
        assert_eq!(index.symbol_at(alias, 7), Some("mesurer"));
        assert_eq!(index.rename_extent_at(alias, 7, "mesurer"), (1, 1));
    }

    /// Renaming the module a view compiles moves the view's binding and the
    /// entry module of the build profile with it, in one step that Undo
    /// takes back whole.
    #[test]
    fn a_module_rename_moves_the_views_binding_with_it() {
        use crate::state::{Cell, CellViewRef, Library, View, ViewType};
        use crate::workbench::code::{SourceFeature, tests::harness};
        use crate::workbench::framework::requests::StandardCommand;
        use rspice_simulation::project_veriloga::build_profile::VerilogABuildProfile;

        let mut harness = harness();
        let reference = CellViewRef::new("behavioral", "gain", "veriloga");
        let mut view = View::new("veriloga", ViewType::VerilogA);
        view.metadata
            .insert("veriloga.module".to_owned(), "gain".to_owned());
        let mut cell = Cell::new(&reference.cell);
        cell.add_view(view);
        let mut library = Library::new(&reference.library);
        library.add_cell(cell);
        harness.model.library_manager.add_library(library);
        let profile_path = ".rspice/veriloga-build.toml";
        let profile = VerilogABuildProfile::starter("gain")
            .to_toml()
            .expect("a starter profile writes");
        let bundle = ProjectSourceBundle::try_new_with_build_profile(
            ProjectSourceOwner::cell_view(reference.clone()),
            "gain.va",
            "module gain(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ V(p, n);\nendmodule\n",
            [ProjectSourceFile::try_new(profile_path, profile).expect("a profile file")],
            [ProjectSourceDependency::try_new("gain.va", profile_path).expect("an edge")],
            Some(profile_path.to_owned()),
        )
        .expect("a valid cell-view bundle");
        let bundle_id = bundle.id();
        harness
            .model
            .workspace
            .content
            .project_sources
            .insert_bundle(bundle)
            .expect("one bundle per cell view");
        harness
            .model
            .workspace
            .open_view(reference.clone(), ViewType::VerilogA);

        open_language_tools_in_bundle(
            &mut SourceFeature::workspace_parts(&mut harness.cx()),
            bundle_id,
            "gain.va",
            "module g".len(),
        )
        .expect("the form opens on the module's name");
        let form = harness
            .state
            .source_editing
            .language_tools
            .as_mut()
            .expect("the form is open");
        assert_eq!(form.query, "gain");
        form.replacement = "amp".to_owned();
        commit_language_rename(&mut SourceFeature::workspace_parts(&mut harness.cx()))
            .expect("the module is renamed");

        let state = |harness: &crate::workbench::code::tests::SourceHarness| {
            let bundle = harness
                .model
                .workspace
                .content
                .project_sources
                .get_bundle(bundle_id)
                .expect("the bundle");
            let entry =
                rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile(
                    bundle,
                )
                .expect("the profile reads")
                .profile
                .entry_modules;
            (
                super::super::source_edit_history::bound_module(&harness.model, &reference)
                    .map(str::to_owned),
                entry,
                bundle.root().content().lines().next().map(str::to_owned),
            )
        };
        assert_eq!(
            state(&harness),
            (
                Some("amp".to_owned()),
                vec!["amp".to_owned()],
                Some("module amp(p, n);".to_owned())
            )
        );
        let taken = harness
            .state
            .source_editing
            .source_edit_history
            .step_in(
                &mut harness.model,
                bundle_id,
                StandardCommand::Undo,
                english(),
            )
            .expect("the rename undoes");
        assert!(taken);
        assert_eq!(
            state(&harness),
            (
                Some("gain".to_owned()),
                vec!["gain".to_owned()],
                Some("module gain(p, n);".to_owned())
            )
        );
    }
}
