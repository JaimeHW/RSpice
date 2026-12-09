//! The Models workspace: every part the project can place, found by name or
//! by kind across the project's model files and the RSpice library, each
//! with what it is, where it is written, what uses it and its curves; the
//! model files themselves, in the order a run reads them; and a document
//! per model being edited.
//!
//! The navigator lists where parts come from, first to last as a run looks
//! a name up. The stage is one page: a bar with the filter and the type,
//! the parts on the left and the part in hand on the right. A model opened
//! for editing is a document tab of its own.

pub(crate) mod card;
pub mod catalog;
mod detail;
mod editor;
mod files;
mod navigator;
mod parts;

use std::sync::Arc;

use egui::Ui;

use crate::ui::widgets::table::TableState;
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

pub use catalog::{Catalog, DeviceClass, SourceKey};
pub use editor::{ModelDocument, open_new_card, open_part};
pub use files::{AddFiles, Keep};

/// The page the part in hand shows under its facts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DetailTab {
    #[default]
    Curves,
    Parameters,
    Text,
}

/// What the Models workspace keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct ModelsWorkspace {
    /// Where the parts shown come from.
    pub scope: SourceKey,
    /// The part in hand, by its catalog key.
    pub selected: Option<String>,
    /// The type of part shown; `None` shows every type.
    pub class: Option<DeviceClass>,
    /// What is typed in the bar's filter.
    pub filter: String,
    pub table: TableState,
    pub tab: DetailTab,
    pub parameters: TableState,
    /// The model files table on the first page.
    pub files_table: TableState,
    /// The models open for editing, in their tabs' order.
    pub documents: Vec<ModelDocument>,
    /// The document in front, by its key; `None` puts the parts in front.
    pub front: Option<String>,
    /// The Add model files dialog, while it is up.
    pub adding: Option<AddFiles>,
    /// The model file the Remove dialog asks about, by its library.
    pub removing: Option<String>,
    /// The New model dialog, while it is up.
    pub creating: Option<files::NewModel>,
    catalog: Option<(u64, Arc<Catalog>)>,
}

impl ModelsWorkspace {
    /// The open document `key` names.
    pub fn document_mut(&mut self, key: &str) -> Option<&mut ModelDocument> {
        self.documents
            .iter_mut()
            .find(|document| document.key == key)
    }

    /// Put the parts in front.
    pub fn show_parts(&mut self) {
        self.front = None;
    }

    /// Close the document `key` names; the parts come in front when it was.
    pub fn close(&mut self, key: &str) {
        self.documents.retain(|document| document.key != key);
        if self.front.as_deref() == Some(key) {
            self.front = None;
        }
    }
}

/// The catalog as the project stands, read again only when it changed.
fn catalog_of(cx: &mut Cx<'_, ModelsFeature>) -> Arc<Catalog> {
    let revision = catalog::revision(cx.model);
    let held = &mut cx.state.workspace.catalog;
    match held {
        Some((made, catalog)) if *made == revision => Arc::clone(catalog),
        _ => {
            let catalog = Arc::new(catalog::build(cx.model));
            *held = Some((revision, Arc::clone(&catalog)));
            catalog
        }
    }
}

/// The workspace's stage: the document in front, or the parts.
pub(crate) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>) {
    let catalog = catalog_of(cx);
    let front = cx.state.workspace.front.clone();
    match front {
        Some(key)
            if cx
                .state
                .workspace
                .documents
                .iter()
                .any(|document| document.key == key) =>
        {
            editor::show(ui, cx, &catalog, &key);
        }
        _ => {
            cx.state.workspace.front = None;
            parts::show(ui, cx, &catalog);
        }
    }
    files::show_dialogs(ui.ctx(), cx, &catalog);
}

/// The workspace's navigator: where parts come from.
pub(crate) fn show_navigator(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>) {
    let catalog = catalog_of(cx);
    navigator::show(ui, &mut cx.state.workspace, &catalog);
}
