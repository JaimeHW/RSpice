//! A draft: a model made for the project that is not saved in it yet.
//!
//! The Models page lists it where it will stand once it is saved, last among
//! the project's own models, in an index of the page's own. The index the
//! project gives everything else has no draft: a run, the Component shelf
//! and Choose model… know only the models the project holds.

use std::path::PathBuf;
use std::sync::Arc;

use rspice_core::library::LibParser;
use rspice_model_library::{DatasheetCurve, ModelSourceContent};

use super::search::PartsSearch;
use super::{Catalog, Kept, PartRow, SourceKey, SourceRow, library_parts};
use crate::state::model_library::ModelLibrary;

/// The place of the draft, which is none among the other parts'.
pub(super) const DRAFT: usize = usize::MAX;

/// A model not saved yet, as a list of parts shows it.
#[derive(Debug)]
pub struct DraftPart {
    row: PartRow,
    /// What a search reads of it.
    pub(super) search: PartsSearch,
}

impl DraftPart {
    /// The model `text` writes, listed under `key` with the datasheet points
    /// `points`, in the library that `library` names for a model of its
    /// name. None where the text writes no model.
    #[must_use]
    pub fn read(
        key: &str,
        text: &str,
        points: &Arc<[DatasheetCurve]>,
        library: impl FnOnce(&str) -> String,
    ) -> Option<Self> {
        let path = PathBuf::from("model.lib");
        let mut read = ModelLibrary::new("model");
        read.read_definitions(&LibParser::new("/").parse_string(text), &path);
        read.root_path = Some(path.clone());
        read.source_contents = vec![ModelSourceContent {
            path,
            bytes: text.as_bytes().to_vec().into(),
        }];
        let rows = library_parts(&read, &SourceKey::All, "", &[]);
        let mut row = rows.into_iter().find(|row| !row.helper)?;
        key.clone_into(&mut row.key);
        row.source_name = library(&row.name);
        row.source = SourceKey::File(row.source_name.clone());
        // No file holds it yet.
        (row.library, row.path, row.site, row.line) = (None, None, None, None);
        row.datasheet = Arc::clone(points);
        Some(Self {
            search: PartsSearch::of(std::iter::once(&row)),
            row,
        })
    }

    /// The model as its row shows it.
    #[must_use]
    pub const fn row(&self) -> &PartRow {
        &self.row
    }
}

/// The draft in an index, and the place of the part it is listed before.
#[derive(Debug, Clone)]
pub(super) struct ListedDraft {
    pub(super) before: usize,
    pub(super) part: Arc<DraftPart>,
}

impl ListedDraft {
    /// Whether `other` is the same draft in the same place.
    pub(super) fn is(&self, other: &Self) -> bool {
        self.before == other.before && Arc::ptr_eq(&self.part, &other.part)
    }
}

impl PartRow {
    /// Whether the part is a draft: it names the library it will be saved
    /// as, which the project does not hold yet.
    #[must_use]
    pub const fn is_draft(&self) -> bool {
        self.library.is_none() && matches!(self.source, SourceKey::File(_))
    }
}

impl Catalog {
    /// The index with the draft `part` in it, after the project's own
    /// models. It has no number in the lookup order: no run reads it.
    #[must_use]
    pub fn with_draft(&self, part: Arc<DraftPart>) -> Self {
        let mut index = self.clone();
        let mut own = (self.sources.iter()).take_while(|source| source.kept == Kept::Project);
        let sources = own.by_ref().count();
        let own = &self.sources[..sources];
        let before = (self.parts.iter())
            .take_while(|part| own.iter().any(|source| source.key == part.source))
            .count();
        let row = part.row();
        index.sources.insert(
            sources,
            SourceRow {
                key: row.source.clone(),
                name: row.source_name.clone(),
                order: None,
                parts: 1,
                kept: Kept::Project,
                path: None,
                sections: Vec::new(),
                about: String::new(),
                includes: Vec::new(),
                skipped: Vec::new(),
                used: 0,
            },
        );
        index.draft = Some(ListedDraft {
            before: self.undefined.len() + before,
            part,
        });
        index
    }

    /// The draft, where it is what `scope` lists.
    #[must_use]
    pub fn draft_in(&self, scope: &SourceKey) -> Option<&PartRow> {
        let draft = self.draft.as_ref().map(|draft| draft.part.row());
        draft.filter(|row| &row.source == scope)
    }
}

#[cfg(test)]
mod tests {
    use super::super::PartQuery;
    use super::*;
    use crate::workbench::app_state::model::Model;

    /// A draft is listed before the project's model files, found by a
    /// search, counted and read back by its key; the index it was put into
    /// has none.
    #[test]
    fn a_draft_is_listed_before_the_model_files() {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        (model.model_library_manager)
            .load_library_bytes("alpha.lib", b".model q1 NPN(BF=90)\n".to_vec(), None)
            .expect("the file reads");
        let index = model.parts_index();
        let points = Arc::default();
        let read =
            |text: &str| DraftPart::read("mine", text, &points, |name| format!("{name} project"));
        assert!(read(".model").is_none(), "a text of no model has no row");
        let draft = read(".model q1 NPN(BF=120)").expect("the text writes a model");
        let listed = index.with_draft(Arc::new(draft));

        let found = |index: &Catalog, scope: &SourceKey, typed: &str| {
            let found = index.find(scope, &PartQuery::new(typed), |part| {
                part.name == "q1" && !part.is_library_device()
            });
            let parts = found.iter().filter_map(|found| index.at(found.place));
            parts.map(|part| part.key.clone()).collect::<Vec<_>>()
        };
        let both = ["mine", "alpha\u{1f}q1"];
        assert_eq!(found(&listed, &SourceKey::All, ""), both);
        assert_eq!(found(&listed, &SourceKey::All, "npn q1"), both);
        let own = SourceKey::File("q1 project".to_owned());
        assert_eq!(found(&listed, &own, ""), ["mine"]);
        assert_eq!(found(&index, &SourceKey::All, ""), ["alpha\u{1f}q1"]);
        assert_eq!(listed.every_part(), index.every_part() + 1);
        assert_eq!(listed.sources[0].key, own);
        assert!(listed.part("mine").is_some_and(PartRow::is_draft));
        assert!(index.part("mine").is_none() && !listed.lists_as(&index));
    }
}
