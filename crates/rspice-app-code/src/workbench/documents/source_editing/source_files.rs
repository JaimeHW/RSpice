//! Exact, transactional source-file lifecycle for project source bundles.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use super::SourceEditingParts;
use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::{ProjectSourceBundle, ProjectSourceFile};
use crate::workbench::{MessageCatalog, MessageId};
use rspice_app_services::workbench::slots::platform::PlatformState;
use rspice_app_state::workbench::app::schematic::edit_authority::ReadOnlyCause;
use rspice_app_state::workbench::app_state::model::Model;

use super::SourceEditingState;
use super::{SourceFileDialogState, VerilogAFileSelection};

pub fn source_file_mutation_block_reason(parts: &SourceEditingParts<'_>) -> Option<String> {
    source_file_mutation_block_reason_in(
        parts.model,
        parts.code,
        parts.platform,
        parts.wb.messages(),
    )
}

/// [`source_file_mutation_block_reason`], over the model, the Code
/// workspace's runtime state and the platform's.
pub fn source_file_mutation_block_reason_in(
    model: &Model,
    code: &SourceEditingState,
    platform: &PlatformState,
    messages: MessageCatalog,
) -> Option<String> {
    block_reason(
        model,
        code,
        platform,
        model.workspace.active_source_bundle(),
    )
    .map(|reason| messages.text(reason))
}

/// Why no file of `bundle` can change now, if none can.
fn block_reason(
    model: &Model,
    code: &SourceEditingState,
    platform: &PlatformState,
    bundle: Option<&ProjectSourceBundle>,
) -> Option<MessageId> {
    standing_block_reason(model, platform, bundle).or_else(|| {
        super::front_veriloga_module(model)
            .is_some_and(|key| code.veriloga.compiles.compiling(&key))
            .then_some(MessageId::SourceWaitsForCompile)
    })
}

/// Why no file of `bundle` can change whatever runs: no project is open, or
/// the source is read-only.
pub fn standing_block_reason(
    model: &Model,
    platform: &PlatformState,
    bundle: Option<&ProjectSourceBundle>,
) -> Option<MessageId> {
    if !platform.project_lifecycle.is_open() {
        Some(MessageId::SourceNeedsProject)
    } else if model.safe_mode.project_read_only() {
        Some(MessageId::SourceProjectReadOnly)
    } else {
        bundle.and_then(|bundle| read_only_reason(model, bundle))
    }
}

/// Why `bundle` takes no edit, if it takes none: a view that compiles it is
/// read-only, for the reason its drawings would be.
pub fn read_only_reason(model: &Model, bundle: &ProjectSourceBundle) -> Option<MessageId> {
    bundle
        .cell_views()
        .find_map(|view| model.view_read_only_cause(view))
        .map(|cause| match cause {
            ReadOnlyCause::Project | ReadOnlyCause::LiveSession => MessageId::SourceProjectReadOnly,
            ReadOnlyCause::HierarchyReference => MessageId::SourceReadOnlyReference,
            ReadOnlyCause::LockedElsewhere => MessageId::SourceLockedElsewhere,
            ReadOnlyCause::ChangedOnDisk => MessageId::SourceCellChangedOnDisk,
            ReadOnlyCause::FileMarkedReadOnly => MessageId::SourceCellMarkedReadOnly,
            ReadOnlyCause::FileNotWritable => MessageId::SourceCellNotWritable,
            ReadOnlyCause::ReadOnlyLibrary => MessageId::SourceLibraryReadOnly,
        })
}

/// Whether the editor of `bundle` takes typing. It does while a compile
/// runs: the compile keeps the text it started from.
pub fn source_bundle_takes_typing(
    model: &Model,
    platform: &PlatformState,
    bundle: &ProjectSourceBundle,
) -> bool {
    standing_block_reason(model, platform, Some(bundle)).is_none()
}

/// Resolve edit authority from persisted document ownership and semantic
/// roles. File extensions and demonstration filenames are never authority.
pub fn source_document_is_editable(
    model: &Model,
    code: &SourceEditingState,
    platform: &PlatformState,
    logical_path: &str,
) -> bool {
    let Some(bundle_id) = model
        .workspace
        .active_source_bundle()
        .map(ProjectSourceBundle::id)
    else {
        return false;
    };
    source_bundle_document_is_editable_in(model, code, platform, bundle_id, logical_path)
}

/// Resolve edit authority for an exact source bundle, over the model, the
/// source editing state and the platform's. A Verilog-A bundle
/// belongs to its cell view.
pub fn source_bundle_document_is_editable_in(
    model: &Model,
    code: &SourceEditingState,
    platform: &PlatformState,
    bundle_id: crate::state::ProjectSourceId,
    logical_path: &str,
) -> bool {
    let bundle = model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id);
    if block_reason(model, code, platform, bundle).is_some() {
        return false;
    }
    source_bundle_contains_document_in(model, platform, bundle_id, logical_path)
}

/// Whether an exact retained document belongs to an authenticated source
/// owner in the currently open project. Read-only policy is intentionally not
/// part of this predicate so find, navigation, and language inspection remain
/// available in safe mode.
pub fn source_bundle_contains_document(
    parts: &SourceEditingParts<'_>,
    bundle_id: crate::state::ProjectSourceId,
    logical_path: &str,
) -> bool {
    source_bundle_contains_document_in(parts.model, parts.platform, bundle_id, logical_path)
}

/// [`source_bundle_contains_document`], over the model and the platform's
/// state.
pub(crate) fn source_bundle_contains_document_in(
    model: &Model,
    platform: &PlatformState,
    bundle_id: crate::state::ProjectSourceId,
    logical_path: &str,
) -> bool {
    if !platform.project_lifecycle.is_open() {
        return false;
    }
    model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id)
        .is_some_and(|bundle| bundle.contains_file(logical_path))
}

/// Open the New file form over `importer_path`, the file of the source in
/// front that the new file is included from.
pub fn open_source_file_dialog(
    parts: &mut SourceEditingParts<'_>,
    importer_path: &str,
) -> Result<(), String> {
    let bundle_id = parts
        .model
        .workspace
        .active_source_bundle()
        .map(ProjectSourceBundle::id)
        .ok_or_else(|| parts.wb.messages().text(MessageId::SourceRemoved))?;
    open_source_file_dialog_in_bundle(parts, bundle_id, importer_path)
}

/// [`open_source_file_dialog`] over the source `bundle_id`.
pub fn open_source_file_dialog_in_bundle(
    parts: &mut SourceEditingParts<'_>,
    bundle_id: crate::state::ProjectSourceId,
    importer_path: &str,
) -> Result<(), String> {
    let messages = parts.wb.messages();
    if let Some(reason) = source_file_mutation_block_reason(parts) {
        return Err(reason);
    }
    if !source_bundle_contains_document(parts, bundle_id, importer_path) {
        return Err(not_in_project(messages, importer_path));
    }
    let bundle = parts
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id)
        .ok_or_else(|| messages.text(MessageId::SourceRemoved))?;
    // A Verilog-A file is added by writing its `include into the file that
    // includes it. A file a role binds — the build profile — is
    // configuration, and a directive written into it would corrupt it, so a
    // new file asked for from there is included from the main file instead.
    let importer_path = if bundle.is_build_profile(importer_path) {
        bundle.root().logical_path().to_owned()
    } else {
        importer_path.to_owned()
    };
    // The new file goes beside the main file, wherever the file that
    // includes it is, and the form names it from there.
    let proposed_path = from_root_folder(
        bundle,
        &unique_suggestion(bundle, bundle.root().logical_path(), default_file_name()),
    );
    parts.code.source_file_dialog = Some(SourceFileDialogState {
        project_id: parts.model.workspace.content.project.id(),
        bundle_id,
        bundle_revision: bundle.revision().get(),
        closure_digest: bundle.closure_digest(),
        source_path: importer_path.clone(),
        importer_path,
        proposed_path,
        error: None,
    });
    Ok(())
}

/// Create the file the New file form names, included from the file it
/// names. Returns what the Console says of it.
pub fn commit_source_file_dialog(parts: &mut SourceEditingParts<'_>) -> Result<String, String> {
    let messages = parts.wb.messages();
    let draft = parts
        .code
        .source_file_dialog
        .clone()
        .ok_or_else(|| messages.text(MessageId::SourceFileDialogClosed))?;
    if let Some(reason) = source_file_mutation_block_reason(parts) {
        return Err(reason);
    }
    if draft.project_id != parts.model.workspace.content.project.id() {
        return Err(messages.text(MessageId::SourceProjectChanged));
    }
    let bundle = parts
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(draft.bundle_id)
        .ok_or_else(|| messages.text(MessageId::SourceRemoved))?;
    if !source_bundle_contains_document(parts, draft.bundle_id, &draft.importer_path) {
        return Err(not_in_project(messages, &draft.importer_path));
    }
    if bundle.revision().get() != draft.bundle_revision
        || bundle.closure_digest() != draft.closure_digest
    {
        return Err(messages.text(MessageId::SourceFileStale));
    }

    let named = draft.proposed_path.trim();
    let logical = beside_root(bundle, named);
    let proposed = logical.as_str();
    let file = ProjectSourceFile::try_new(proposed, new_file_template())
        .map_err(|error| error.to_string())?;
    // The include goes at the start of the line the importer's caret is on.
    let line = parts
        .code
        .source_carets
        .get(&(draft.bundle_id, draft.importer_path.clone()))
        .and_then(|caret| {
            bundle
                .file_content(&draft.importer_path)
                .map(|text| text.chars().take(*caret).filter(|c| *c == '\n').count())
        });
    // A source kept in files has the new file on disk at once, beside its
    // main file; a file already there is never written over.
    #[cfg(not(target_arch = "wasm32"))]
    let disk = match new_file_on_disk(parts.model, bundle, proposed) {
        Some(path) => Some(
            crate::state::workspace::write_new_source_file(&path, &new_file_template())
                .map(|digest| (path, digest))?,
        ),
        None => None,
    };
    let added = parts
        .model
        .workspace
        .content
        .add_project_source_bundle_file(draft.bundle_id, &draft.importer_path, file, line);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((path, digest)) = disk {
        if added.is_err() {
            let _ = std::fs::remove_file(path);
        } else {
            parts
                .model
                .workspace
                .content
                .project_sources
                .record_disk_text(draft.bundle_id, proposed, digest);
        }
    }
    let changed = added.map_err(|error| error.to_string())?;
    if !changed {
        parts.code.source_file_dialog = None;
        return Ok(messages.text(MessageId::SourceFileNothingChanged));
    }
    parts.code.veriloga.selected_file = Some(VerilogAFileSelection {
        bundle_id: draft.bundle_id,
        logical_path: proposed.to_owned(),
    });
    super::veriloga::invalidate_veriloga_evidence_in(parts.model, parts.code, draft.bundle_id);
    parts.code.source_file_dialog = None;
    let message = messages.format(MessageId::SourceFileCreated, &[("file", named)]);
    parts
        .model
        .record(LogSeverity::Info, LogSource::Studio, message.clone());
    Ok(message)
}

/// Where on disk the file `logical_path` of `bundle` goes, when the source
/// is kept in files: by its path from the main file's folder.
#[cfg(not(target_arch = "wasm32"))]
fn new_file_on_disk(
    model: &crate::workbench::app_state::Model,
    bundle: &crate::state::ProjectSourceBundle,
    logical_path: &str,
) -> Option<std::path::PathBuf> {
    let root = bundle.file_path(model.workspace.content.project.data_root())?;
    let folder = bundle
        .root()
        .logical_path()
        .rsplit_once('/')
        .map_or("", |(folder, _)| folder);
    let relative = if folder.is_empty() {
        logical_path
    } else {
        logical_path.strip_prefix(folder)?.strip_prefix('/')?
    };
    Some(root.parent()?.join(relative))
}

/// `file` is no longer one of the project's source files.
fn not_in_project(messages: MessageCatalog, file: &str) -> String {
    messages.format(MessageId::SourceNotInProject, &[("file", file)])
}

/// The logical path of the file `name` names from the folder of `bundle`'s
/// main file.
pub fn beside_root(bundle: &ProjectSourceBundle, name: &str) -> String {
    match bundle.root().logical_path().rsplit_once('/') {
        Some((folder, _)) => format!("{folder}/{name}"),
        None => name.to_owned(),
    }
}

/// The file at `logical_path` named from the folder of `bundle`'s main
/// file, or by its file name when it is elsewhere.
pub fn from_root_folder(bundle: &ProjectSourceBundle, logical_path: &str) -> String {
    match bundle.root().logical_path().rsplit_once('/') {
        Some((folder, _)) => logical_path
            .strip_prefix(folder)
            .and_then(|path| path.strip_prefix('/'))
            .map_or_else(
                || crate::workbench::app::dialogs::source_document::leaf_name(logical_path),
                str::to_owned,
            ),
        None => logical_path.to_owned(),
    }
}

fn default_file_name() -> &'static str {
    "untitled.va"
}

fn unique_suggestion(
    bundle: &crate::state::ProjectSourceBundle,
    anchor: &str,
    file_name: impl AsRef<str>,
) -> String {
    let directory = anchor
        .rsplit_once('/')
        .map_or("", |(directory, _)| directory);
    let requested = file_name.as_ref();
    let (stem, extension) = requested
        .rsplit_once('.')
        .map_or((requested, ""), |(stem, extension)| (stem, extension));
    for index in 0_u32..10_000 {
        let suffix = if index == 0 {
            String::new()
        } else {
            format!("_{index}")
        };
        let file = if extension.is_empty() {
            format!("{stem}{suffix}")
        } else {
            format!("{stem}{suffix}.{extension}")
        };
        let candidate = if directory.is_empty() {
            file
        } else {
            format!("{directory}/{file}")
        };
        if !bundle.contains_file(&candidate) {
            return candidate;
        }
    }
    format!("{requested}.new")
}

/// The files a new or duplicated Verilog-A file can be included from: the
/// main file and every other file no role binds, main file first. A file a
/// role binds is configuration, and an `include written into it would
/// corrupt it.
pub fn veriloga_include_hosts(bundle: &ProjectSourceBundle) -> Vec<String> {
    std::iter::once(bundle.root().logical_path())
        .chain(
            bundle
                .files()
                .iter()
                .map(ProjectSourceFile::logical_path)
                .filter(|path| !bundle.is_build_profile(path)),
        )
        .map(str::to_owned)
        .collect()
}

/// What a new file starts with: the standard headers it needs, so it
/// compiles on its own terms wherever it is included; the reader's caret
/// goes under them.
fn new_file_template() -> String {
    "`include \"constants.vams\"\n`include \"disciplines.vams\"\n\n".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ProjectSourceOwner;
    use crate::workbench::code::{
        SourceFeature,
        tests::{SourceHarness, harness},
    };

    #[test]
    fn production_source_lifecycle_has_no_panic_based_state_transitions() {
        let production = crate::source_guard::production_half(include_str!("source_files.rs"));
        for forbidden in [".expect(", ".unwrap(", "panic!("] {
            assert!(
                !production.contains(forbidden),
                "production source lifecycle contains panic shortcut {forbidden}"
            );
        }
    }

    fn veriloga_reference() -> crate::state::CellViewRef {
        crate::state::CellViewRef::new("behavioral", "gain", "veriloga")
    }

    /// A test app with the Verilog-A view `behavioral/gain/veriloga` open
    /// over a one-file bundle.
    fn veriloga_view_app() -> SourceHarness {
        let mut harness = harness();
        let reference = veriloga_reference();
        let mut view = crate::state::View::new("veriloga", crate::state::ViewType::VerilogA);
        view.metadata
            .insert("veriloga.module".to_owned(), "gain".to_owned());
        let mut cell = crate::state::Cell::new(&reference.cell);
        cell.add_view(view);
        let mut library = crate::state::Library::new(&reference.library);
        library.add_cell(cell);
        harness.model.library_manager.add_library(library);
        harness.model.workspace
            .content
            .project_sources
            .insert_bundle(
                ProjectSourceBundle::try_new(
                    ProjectSourceOwner::cell_view(reference.clone()),
                    "gain.va",
                    "module gain(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ V(p, n);\nendmodule\n",
                    [],
                    [],
                )
                .expect("a valid cell-view bundle"),
            )
            .expect("one bundle per cell view");
        harness
            .model
            .workspace
            .open_view(reference, crate::state::ViewType::VerilogA);
        harness
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn verilog_a_bundle(harness: &SourceHarness) -> &crate::state::ProjectSourceBundle {
        harness
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(veriloga_reference()))
            .expect("the test project has a Verilog-A bundle")
    }

    #[test]
    fn editor_authority_rejects_closed_read_only_and_missing_sources() {
        let mut harness = veriloga_view_app();
        let verilog_owner = ProjectSourceOwner::cell_view(veriloga_reference());
        let verilog_root = harness
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&verilog_owner)
            .expect("test Verilog-A bundle")
            .root()
            .logical_path()
            .to_owned();
        let editable = |harness: &SourceHarness, path: &str| {
            source_document_is_editable(
                &harness.model,
                &harness.state.source_editing,
                &harness.platform,
                path,
            )
        };

        assert!(editable(&harness, &verilog_root));
        assert!(!editable(&harness, "missing/model.va"));

        harness.close_project_session();
        assert!(!editable(&harness, &verilog_root));

        harness.open_project_session();
        harness.model.safe_mode.activate(
            crate::state::write_policy::LocalSafeModeOptions {
                open_project_read_only: true,
                ..Default::default()
            },
            String::new(),
        );
        assert!(!editable(&harness, &verilog_root));
    }

    /// The source of a cell of a read-only library, or of one open as a
    /// read-only reference, takes no typing and no edit, as its drawings
    /// take none.
    #[test]
    fn the_source_of_a_read_only_cell_is_read_only() {
        let mut harness = veriloga_view_app();
        harness.open_project_session();
        let selected = crate::workbench::documents::source_editing::selected_veriloga_source_in(
            &harness.model,
        )
        .expect("the open source");
        let root = selected.document().logical_path().to_owned();
        let type_a_line = |harness: &mut SourceHarness| {
            crate::workbench::documents::source_editing::veriloga::replace_selected_veriloga_file_in(
                &mut harness.model,
                &mut harness.state.source_editing,
                &selected,
                &root,
                format!("{}// typed\n", selected.document().content()),
            )
        };
        let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
        let read_only = |harness: &mut SourceHarness, reason: MessageId| {
            assert!(!source_bundle_takes_typing(
                &harness.model,
                &harness.platform,
                selected.bundle()
            ));
            assert!(!source_document_is_editable(
                &harness.model,
                &harness.state.source_editing,
                &harness.platform,
                &root
            ));
            assert_eq!(type_a_line(harness), Err(messages.text(reason)));
        };
        let set_library = |harness: &mut SourceHarness, read_only: bool| {
            harness
                .model
                .library_manager
                .get_library_mut("behavioral")
                .expect("the library")
                .read_only = read_only;
        };
        set_library(&mut harness, true);
        read_only(&mut harness, MessageId::SourceLibraryReadOnly);
        set_library(&mut harness, false);
        let content = &mut harness.model.workspace.content;
        content.set_active_read_only_reference(true);
        read_only(&mut harness, MessageId::SourceReadOnlyReference);
        harness
            .model
            .workspace
            .content
            .set_active_read_only_reference(false);
        assert_eq!(type_a_line(&mut harness), Ok(true));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_new_file_is_persisted_transactionally() {
        let mut harness = veriloga_view_app();
        harness.model.workspace.content.mark_project_sources_clean();
        let root = verilog_a_bundle(&harness).root().logical_path().to_owned();

        open_source_file_dialog(
            &mut SourceFeature::workspace_parts(&mut harness.cx()),
            &root,
        )
        .unwrap();
        harness
            .state
            .source_editing
            .source_file_dialog
            .as_mut()
            .unwrap()
            .proposed_path = "models/helper.va".to_owned();
        commit_source_file_dialog(&mut SourceFeature::workspace_parts(&mut harness.cx())).unwrap();
        assert!(verilog_a_bundle(&harness).contains_file("models/helper.va"));
        assert!(harness.model.workspace.content.project_sources_dirty);
    }

    /// New source in a cell view's bundle refuses a path that differs from a
    /// file it holds only by Unicode case, the root's included, and leaves the
    /// bundle as it was.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn new_source_in_a_cell_bundle_rejects_unicode_case_alias_paths() {
        let mut harness = veriloga_view_app();
        let root = verilog_a_bundle(&harness).root().logical_path().to_owned();
        let create = |harness: &mut SourceHarness, path: &str| {
            open_source_file_dialog(
                &mut SourceFeature::workspace_parts(&mut harness.cx()),
                &root,
            )
            .unwrap();
            harness
                .state
                .source_editing
                .source_file_dialog
                .as_mut()
                .unwrap()
                .proposed_path = path.to_owned();
            let result =
                commit_source_file_dialog(&mut SourceFeature::workspace_parts(&mut harness.cx()));
            harness.state.source_editing.source_file_dialog = None;
            result
        };
        create(&mut harness, "Models/étage.va").expect("a new path is created");
        let before = verilog_a_bundle(&harness).clone();

        for alias in ["MODELS/ÉTAGE.VA", "models/Étage.va", "GAIN.VA"] {
            let error = create(&mut harness, alias).expect_err(alias);
            assert!(error.contains("case-insensitively"), "{alias}: {error}");
            assert_eq!(
                verilog_a_bundle(&harness),
                &before,
                "{alias} changed nothing"
            );
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn source_file_commit_rejects_a_stale_bundle_transaction() {
        let mut harness = veriloga_view_app();
        let root = verilog_a_bundle(&harness).root().logical_path().to_owned();
        let bundle_id = verilog_a_bundle(&harness).id();
        let before = verilog_a_bundle(&harness).closure_digest();
        open_source_file_dialog(
            &mut SourceFeature::workspace_parts(&mut harness.cx()),
            &root,
        )
        .unwrap();
        harness
            .model
            .workspace
            .content
            .replace_project_source_bundle_file(
                bundle_id,
                &root,
                "module changed; endmodule\n".to_owned(),
            )
            .unwrap();

        let error =
            commit_source_file_dialog(&mut SourceFeature::workspace_parts(&mut harness.cx()))
                .unwrap_err();
        assert!(error.contains("changed while this was open"), "{error}");
        assert_ne!(verilog_a_bundle(&harness).closure_digest(), before);
        assert!(!verilog_a_bundle(&harness).contains_file("untitled.va"));
    }
}
