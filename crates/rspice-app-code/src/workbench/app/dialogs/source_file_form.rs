//! New file for a Verilog-A source: the form that names a new file and the
//! file that includes it.
//!
//! The Files rail's header and a file row's menu open it. The form states the
//! name the file is given and the file that includes it, and refuses before
//! the click rather than after it: a name the source would reject is said
//! under the field in plain words.
//!
//! The draft is the source editing state's `source_file_dialog`; committing goes
//! through the same transaction every other surface uses.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use egui::{Context, Id};

use crate::state::project_sources::ProjectSourceError;
use crate::state::{ProjectSourceBundle, ProjectSourceFile, project_source_paths_equal};
use crate::ui::widgets::{CommandForm, DialogChoice, FieldLine};
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::code::commands::SourceDocumentRequest;
use crate::workbench::documents::source_editing::{
    self, SourceEditingState, SourceFileDialogState,
};
use crate::workbench::{MessageCatalog, MessageId};

/// The name field every form of this family edits.
const NAME_FIELD: &str = "workbench.source-file.name";
/// The picker of the file a new file is included from.
const INCLUDED_FROM: &str = "workbench.source-file.included-from";

/// Draw the open New file form. Returns the commit for the shell to carry
/// out; Cancel and Esc close the draft here.
pub(in crate::workbench) fn render(
    code: &mut SourceEditingState,
    model: &Model,
    platform: &PlatformState,
    messages: MessageCatalog,
    ctx: &Context,
) -> Option<SourceDocumentRequest> {
    let draft = code.source_file_dialog.clone()?;
    let bundle = model
        .workspace
        .content
        .project_sources
        .get_bundle(draft.bundle_id);
    let blocked = source_editing::source_file_mutation_block_reason_in(model, platform, messages);
    let stale = bundle.is_none_or(|bundle| {
        draft.project_id != model.workspace.content.project.id()
            || bundle.revision().get() != draft.bundle_revision
            || bundle.closure_digest() != draft.closure_digest
    });
    let stale_text = messages.text(MessageId::SourceFileStale);
    let hosts = bundle.map_or_else(Vec::new, source_editing::veriloga_include_hosts);
    // Each file is named from the main file's folder, as the name field
    // names the new one.
    let named = |path: &str| {
        bundle.map_or_else(
            || path.to_owned(),
            |bundle| source_editing::from_root_folder(bundle, path),
        )
    };
    let host_names = hosts.iter().map(|host| named(host)).collect::<Vec<_>>();
    let name = check_name(bundle, &draft, messages);

    let title = messages.text(MessageId::SourceFileNewTitle);
    let primary = messages.text(MessageId::SourceCreatePrimary);
    let enter_name = messages.text(MessageId::SourceFileEnterName);
    let status: Result<Option<&str>, &str> = if let Some(reason) = blocked.as_deref() {
        Err(reason)
    } else if stale {
        Err(&stale_text)
    } else if name == NameCheck::Empty {
        Ok(Some(&enter_name))
    } else {
        Ok(None)
    };
    let ready = blocked.is_none() && !stale && draft.error.is_none() && name == NameCheck::Ready;

    // What the name field's line says: the commit's failure, else why the
    // name is refused.
    let name_line = draft.error.clone().or_else(|| match &name {
        NameCheck::Refused(reason) => Some(reason.clone()),
        _ => None,
    });
    // The include goes where the importer's caret is, or after its other
    // includes when it has never been opened.
    let at_caret = code
        .source_carets
        .contains_key(&(draft.bundle_id, draft.importer_path.clone()));
    let adds = messages.format(
        if at_caret {
            MessageId::SourceFileAddsInclude
        } else {
            MessageId::SourceFileAddsIncludeAfter
        },
        &[("file", &named(&draft.importer_path))],
    );

    let mut proposed = draft.proposed_path.clone();
    let mut importer = draft.importer_path.clone();
    let mut edited = false;
    let choice = CommandForm::new(&title, &primary)
        .primary_enabled(ready)
        .fields_enabled(blocked.is_none())
        .status(status)
        .show(ctx, |rows| {
            let field = Id::new(NAME_FIELD);
            let label = messages.text(MessageId::SourceFileName);
            let response = rows.text(&label, field, &mut proposed, "");
            edited |= response.changed();
            // The form keeps the stem selected for the keyboard to land on;
            // a name keeps its folder and extension.
            if !response.has_focus() {
                select_stem(ctx, field, &proposed);
            }
            let line = match name_line.as_deref() {
                Some(error) => FieldLine::Error(error),
                None => FieldLine::Blank,
            };
            rows.field_line(Some(field), line);
            let label = messages.text(MessageId::SourceFileIncludedFrom);
            let shown = named(&importer);
            if hosts.len() >= 2 {
                if let Some(index) = rows.select(&label, INCLUDED_FROM, &shown, &host_names)
                    && let Some(host) = hosts.get(index)
                {
                    edited |= *host != importer;
                    importer.clone_from(host);
                }
            } else {
                rows.value_mono(&label, &shown);
            }
            rows.field_line(None, FieldLine::Derived(&adds));
            Some(field)
        });
    if let Some(open) = code.source_file_dialog.as_mut() {
        open.proposed_path = proposed;
        open.importer_path = importer;
        if edited {
            open.error = None;
        }
    }
    match choice {
        DialogChoice::Primary if ready => Some(SourceDocumentRequest::CommitNewFile),
        DialogChoice::Ghost | DialogChoice::Secondary | DialogChoice::Cancelled => {
            code.source_file_dialog = None;
            None
        }
        DialogChoice::Primary | DialogChoice::None => None,
    }
}

/// Where the name the reader typed stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NameCheck {
    /// Nothing typed.
    Empty,
    /// Why the bundle would refuse it, in words.
    Refused(String),
    Ready,
}

/// Judge the draft's name as the commit would, before the commit.
fn check_name(
    bundle: Option<&ProjectSourceBundle>,
    draft: &SourceFileDialogState,
    messages: MessageCatalog,
) -> NameCheck {
    let typed = draft.proposed_path.trim();
    if typed.is_empty() {
        return NameCheck::Empty;
    }
    let logical = bundle.map_or_else(
        || typed.to_owned(),
        |bundle| source_editing::beside_root(bundle, typed),
    );
    let name = logical.as_str();
    let refused =
        |error: ProjectSourceError| NameCheck::Refused(name_error(&error, name, messages));
    if let Err(error) = ProjectSourceFile::try_new(name, String::new()) {
        return refused(error);
    }
    if let Some(bundle) = bundle
        && bundle.contains_file(name)
    {
        let existing = std::iter::once(bundle.root().logical_path())
            .chain(bundle.files().iter().map(ProjectSourceFile::logical_path))
            .find(|path| project_source_paths_equal(path, name))
            .unwrap_or(name);
        let existing = source_editing::from_root_folder(bundle, existing);
        return NameCheck::Refused(
            messages.format(MessageId::SourceFileExists, &[("name", &existing)]),
        );
    }
    NameCheck::Ready
}

/// A refused name in the reader's words rather than the bundle's.
fn name_error(error: &ProjectSourceError, name: &str, messages: MessageCatalog) -> String {
    match error {
        ProjectSourceError::InvalidLogicalPathCharacter { .. }
        | ProjectSourceError::InvalidFileNameCharacters => {
            messages.text(MessageId::SourceFileNameCharacters)
        }
        ProjectSourceError::ReservedLogicalPath { .. } | ProjectSourceError::ReservedFileName => {
            messages.text(MessageId::SourceFileNameReserved)
        }
        ProjectSourceError::LogicalPathTooLong { limit, .. } => messages.format(
            MessageId::SourceFileNameTooLong,
            &[("limit", &limit.to_string())],
        ),
        ProjectSourceError::InvalidFileNameExtension { accepted, .. } => messages.format(
            MessageId::SourceFileMainExtension,
            &[("accepted", accepted)],
        ),
        ProjectSourceError::DuplicateLogicalPath { logical_path } => {
            messages.format(MessageId::SourceFileExists, &[("name", logical_path)])
        }
        ProjectSourceError::InvalidLogicalPath { .. }
        | ProjectSourceError::InvalidFileNamePath
        | ProjectSourceError::InvalidFileNameWhitespace => {
            path_shape(name).map_or_else(|| error.to_string(), |shape| messages.text(shape))
        }
        other => other.to_string(),
    }
}

/// What is wrong with the shape of a path the bundle refused as malformed,
/// read off the path itself.
fn path_shape(name: &str) -> Option<MessageId> {
    if name.contains('\\') {
        return Some(MessageId::SourceFileNameBackslash);
    }
    if name.starts_with('/') || name.chars().nth(1) == Some(':') {
        return Some(MessageId::SourceFileNameAbsolute);
    }
    name.split('/').find_map(|part| {
        if part.is_empty() || part == "." || part == ".." {
            Some(MessageId::SourceFileNameEmptyPart)
        } else if part != part.trim() {
            Some(MessageId::SourceFileNameEdgeSpace)
        } else if part.ends_with('.') {
            Some(MessageId::SourceFileNameTrailingPeriod)
        } else {
            None
        }
    })
}

/// The characters of `path`'s leaf stem: from after its last `/` up to the
/// leaf's last `.`, or the whole leaf when it has no `.` or starts with one.
fn stem_range(path: &str) -> (usize, usize) {
    let leaf_start = path.rfind('/').map_or(0, |slash| slash + 1);
    let end = match path[leaf_start..].rfind('.') {
        None | Some(0) => path.len(),
        Some(dot) => leaf_start + dot,
    };
    (
        path[..leaf_start].chars().count(),
        path[..end].chars().count(),
    )
}

/// Select only the stem of `value` in the field `id`, for the keyboard to
/// land on as every file manager does: typing replaces `untitled` and keeps
/// `.va`.
pub(in crate::workbench) fn select_stem(ctx: &Context, id: Id, value: &str) {
    if value.is_empty() {
        return;
    }
    let (start, end) = stem_range(value);
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(start),
            egui::text::CCursor::new(end),
        )));
    egui::TextEdit::store_state(ctx, id, state);
}

#[cfg(test)]
pub(crate) mod tests;
