//! What a test reads from the project's model libraries, read without
//! touching the host's files.

use rspice_vocabulary::product::ModelSections;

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
/// choice for it, the file's typical section, as adding the file chooses
/// it; with a choice, the sections it names, or none, which reads no
/// section.
#[must_use]
pub fn corners_read(library: &ModelLibrary, choices: &[ModelFileChoice]) -> Vec<Option<String>> {
    match model_file_choice(choices, &library.name) {
        None => vec![library.typical_section()],
        Some(choice) if choice.sections.is_empty() => vec![None],
        Some(choice) => choice.sections.iter().cloned().map(Some).collect(),
    }
}

/// The section names a test making `choices` reads from `library`, where
/// its run set's rows read `rows` of the files they name: for such a file
/// every section the rows read of it, the nominal point's first; for any
/// other, the sections the test chooses of it. The one reading the run's
/// nominal point and every design-time lookup of a name share: with
/// [`ModelSections::chosen`] it is the test's own choice alone.
#[must_use]
pub fn sections_read(
    library: &ModelLibrary,
    choices: &[ModelFileChoice],
    rows: &ModelSections,
) -> Vec<String> {
    let corners = match rows.of(&library.name) {
        Some(sections) => sections.to_vec(),
        None => corners_read(library, choices)
            .into_iter()
            .flatten()
            .collect(),
    };
    let mut read: Vec<String> = Vec::new();
    for section in corners
        .iter()
        .flat_map(|corner| library.sections_of_corner(corner))
    {
        if !read.iter().any(|held| held.eq_ignore_ascii_case(&section)) {
            read.push(section);
        }
    }
    read
}
