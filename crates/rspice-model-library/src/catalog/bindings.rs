//! What a test reads from the project's model libraries, read without
//! touching the host's files.

use super::ModelCatalog;
use crate::{ModelFileChoice, ModelLibrary, model_file_choice, reads_model_file};

impl ModelCatalog {
    /// The project's libraries in lookup order: its own models, then its
    /// model files, each in the order the project lists them.
    #[must_use]
    pub fn lookup_order(&self) -> Vec<&ModelLibrary> {
        let (mut ordered, files): (Vec<_>, Vec<_>) = self
            .libraries()
            .partition(|library| library.source_authority.is_project_owned());
        ordered.extend(files);
        ordered
    }

    /// What a test making `choices` reads, in lookup order: each library it
    /// reads that has a file or kept bytes, once for each corner it reads
    /// the library under.
    #[must_use]
    pub fn sources_read(
        &self,
        choices: &[ModelFileChoice],
    ) -> Vec<(&ModelLibrary, Option<String>)> {
        self.lookup_order()
            .into_iter()
            .filter(|library| {
                library.has_execution_source() && reads_model_file(choices, &library.name)
            })
            .flat_map(|library| {
                corners_read(library, choices)
                    .into_iter()
                    .map(move |corner| (library, corner))
            })
            .collect()
    }
}

/// The corners a test making `choices` reads `library` under: with no
/// choice for it, the one the file was added with; with a choice, the
/// sections it names, or none, which reads the section named for the run's
/// process.
#[must_use]
pub fn corners_read(library: &ModelLibrary, choices: &[ModelFileChoice]) -> Vec<Option<String>> {
    match model_file_choice(choices, &library.name) {
        None => vec![library.selected_corner.clone()],
        Some(choice) if choice.sections.is_empty() => vec![None],
        Some(choice) => choice.sections.iter().cloned().map(Some).collect(),
    }
}

/// The section names a test making `choices` reads from `library`.
#[must_use]
pub fn sections_read(library: &ModelLibrary, choices: &[ModelFileChoice]) -> Vec<String> {
    corners_read(library, choices)
        .into_iter()
        .flatten()
        .flat_map(|corner| library.sections_of_corner(&corner))
        .collect()
}
