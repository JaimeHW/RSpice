//! The copy of a model that is not saved in the project yet, as the page
//! lists it: a model of the project's own, where it will stand once it is
//! saved, apart from the part it was copied from.

use std::sync::Arc;

use egui::Ui;
use rspice_model_library::DatasheetCurve;

use crate::state::model_library::{LibraryPartKind, ModelLibraryManager};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

use super::super::model_curves::{EditedText, RunReads, TextPart};
use super::ModelsWorkspace;
use super::catalog::{Catalog, DraftPart, SourceKey};
use super::editor::{ModelEdit, copied_from};

/// The copy being edited as the page last listed it.
#[derive(Debug, Clone)]
pub(super) struct ListedDraft {
    /// The key the copy is edited under.
    key: String,
    /// The text and the points its row was read from.
    text: u64,
    points: Arc<[DatasheetCurve]>,
    part: Arc<DraftPart>,
    /// The project's index, and that index with the copy in it.
    index: Arc<Catalog>,
    listed: Arc<Catalog>,
}

impl ListedDraft {
    fn source(&self) -> &SourceKey {
        &self.part.row().source
    }
}

/// The project's `index` with the copy being edited in it, while there is
/// one that was never saved. Its row follows its text when the page turns
/// back to the parts, not with every key typed in the editor.
pub(super) fn listed(
    workspace: &mut ModelsWorkspace,
    manager: &ModelLibraryManager,
    index: Arc<Catalog>,
) -> Arc<Catalog> {
    let held = workspace.draft.take();
    let copy = (workspace.editing.as_ref()).filter(|edit| edit.new && !edit.is_from_scratch());
    let now = copy.and_then(|edit| {
        let read = held.as_ref().filter(|held| {
            held.key == edit.key
                && manager.get_library(&held.part.row().source_name).is_none()
                && (workspace.editor_shown
                    || held.text == edit.text.revision() && Arc::ptr_eq(&held.points, &edit.points))
        });
        match read {
            Some(held) if Arc::ptr_eq(&held.index, &index) => Some(held.clone()),
            Some(held) => Some(ListedDraft {
                listed: Arc::new(index.with_draft(Arc::clone(&held.part))),
                index: Arc::clone(&index),
                ..held.clone()
            }),
            None => {
                let part = Arc::new(edit.as_draft(manager)?);
                Some(ListedDraft {
                    key: edit.key.clone(),
                    text: edit.text.revision(),
                    points: Arc::clone(&edit.points),
                    listed: Arc::new(index.with_draft(Arc::clone(&part))),
                    index: Arc::clone(&index),
                    part,
                })
            }
        }
    });
    if let Some(held) = held {
        follow(workspace, &held, now.as_ref());
    }
    let listed = now.as_ref().map(|now| Arc::clone(&now.listed));
    workspace.draft = now;
    listed.unwrap_or(index)
}

/// Keep the page on the copy it showed, `held`: under the name its text
/// gives it now, or, once it is let go, on the part it was copied from.
fn follow(workspace: &mut ModelsWorkspace, held: &ListedDraft, now: Option<&ListedDraft>) {
    let now = now.filter(|now| now.key == held.key);
    if now.is_none() && workspace.selected.as_ref() == Some(&held.key) {
        workspace.selected = Some(copied_from(&held.key).to_owned());
    }
    if &workspace.scope == held.source() {
        workspace.scope = now.map_or(SourceKey::All, |now| now.source().clone());
    }
}

/// Keep the page on the copy it showed now that it is saved: `edit`, which
/// was edited under the key `was`, is the library `library` of the project.
pub(super) fn saved_as(
    draft: Option<&ListedDraft>,
    selected: &mut Option<String>,
    scope: &mut SourceKey,
    was: &str,
    edit: &ModelEdit,
    library: &str,
) {
    if selected.as_deref() == Some(was) {
        *selected = Some(edit.key.clone());
    }
    if draft.is_some_and(|draft| draft.key == was && draft.source() == scope) {
        *scope = SourceKey::File(library.to_owned());
    }
}

/// The curves of the copy as its text stands, drawn where the part it
/// copies stands.
pub(super) fn show_curves(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>) {
    let Some(edit) = cx.state.workspace.editing.as_ref() else {
        return;
    };
    let manager = &cx.model.model_library_manager;
    let text = edit.text.as_cow();
    let part = TextPart {
        edited: EditedText {
            library: (edit.library.as_deref()).and_then(|name| manager.get_library(name)),
            part_id: &edit.card,
            kind: if edit.subcircuit {
                LibraryPartKind::Subcircuit
            } else {
                LibraryPartKind::Model
            },
            site: edit.site.as_ref(),
            saved: &edit.saved,
            text: &text,
        },
        fitting: false,
        datasheet: &edit.points,
    };
    let reads = RunReads::of(cx.model);
    let _ = part.show(ui, &reads, &mut cx.state.model_curves, &[]);
}
